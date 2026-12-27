use crate::editor::Cx;
use ba_blend::Value;
use ba_core::brush_essentials::{ESSENTIALS,Essentials};
use egui::{Align,Align2,Color32,ColorImage,FontId,Layout,Rect,ScrollArea,Sense,Stroke,StrokeKind,TextureHandle,TextureOptions,Ui,UiBuilder,pos2,vec2};
use serde_json::json;

const STATE:&str=r#"
const s=C.window.screen.areas[params.area]?.spaces[0];
return [s?.show_region_asset_shelf,C.scene.tool_settings[params.slot]?.brush?.name,s?.studio_asset_shelf_unseen];
"#;
pub(super) const HEIGHT:f32=76.0;

#[derive(Default)]
pub(super) struct BrushShelf {
    inventory:Option<(&'static Essentials,Vec<Tile>)>,
    catalog:Option<&'static str>,
    catalogs:Vec<&'static str>,
    filter:String,
    initialized:Option<i64>,
}

struct Tile {
    value:Value<'static>,
    catalog:Option<&'static str>,
    preview:Option<Option<TextureHandle>>,
}

fn thumbnail(brush:Value<'_>) -> Option<ColorImage> {
    let preview=brush.follow("preview")?;
    [0,1].into_iter().find_map(|scale| {
        let dimension=|name|usize::try_from(preview.field(name)?.at(scale)?.int("")).ok();
        let size=[dimension("w")?,dimension("h")?];
        if size.into_iter().any(|x|x==0||x>1024) {return None;}
        let ptr=preview.field("rect")?.at(scale)?.ptr("");
        let stride=size[0]*4;
        let bytes=preview.local_payload(ptr)?.get(..stride*size[1])?;
        let rgba:Vec<_>=bytes.chunks_exact(stride).rev().flat_map(|row|row.iter().copied()).collect();
        Some(ColorImage::from_rgba_premultiplied(size,&rgba))
    })
}

impl BrushShelf {
    pub(super) fn visible(&mut self,mode:u32,cx:&mut Cx<'_>)->Option<(&'static Essentials,String)> {
        let bundle=ESSENTIALS.iter().find(|b|b.mode==i64::from(mode))?;
        let data=cx.client.panel_query(&format!("brush-shelf:{}:{}",cx.area,mode),STATE,
            json!({"area":cx.area,"slot":bundle.rna}),crate::client::PanelReadScope::SelectionInvariant)
            .and_then(|r|r.as_ref().ok())?;
        let shown=data[0]==true;
        let default=!matches!(mode,1024|2048) && data[2]==true;
        if !default {self.initialized=None;}
        if !shown && !default {return None;}
        let active=data[1].as_str().unwrap_or(bundle.default).to_owned();
        if default && self.initialized!=Some(bundle.mode) {
            self.initialized=Some(bundle.mode);
            cx.client.set(&crate::fields::space(cx.area),"show_region_asset_shelf",json!(true));
        }
        Some((bundle,active))
    }

    pub(super) fn draw(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,bounds:Rect,bundle:&'static Essentials,active:&str) {
        if !bounds.is_positive() {return;}
        cx.register_region("ASSET_SHELF",bounds);
        let Some(file)=bundle.file.as_ref() else{return;};
        if self.inventory.as_ref().is_none_or(|(current,_)|current.mode!=bundle.mode) {
            let mut rows:Vec<_>=file.ids("BR").filter(|brush|brush.ptr("id.lib")==0 && brush.ptr("id.asset_data")!=0
                && brush.int("ob_mode")&bundle.mode!=0)
                .map(|value|{
                    let catalog=value.follow("id.asset_data").and_then(|meta|meta.string("catalog_simple_name").split('-').nth(2))
                        .filter(|name|!name.is_empty());
                    Tile{value,catalog,preview:None}
                }).collect();
            rows.sort_unstable_by_key(|tile|tile.value.id_name());
            self.catalogs.clear();
            self.catalogs.extend(rows.iter().filter_map(|tile|tile.catalog));
            self.catalogs.sort_unstable();
            self.catalogs.dedup();
            self.catalog=None;
            self.inventory=Some((bundle,rows));
        }
        let mut shelf=ui.new_child(UiBuilder::new().id_salt("brush-shelf").max_rect(bounds));
        shelf.set_clip_rect(ui.clip_rect().intersect(bounds));
        shelf.painter().rect_filled(bounds,0.,Color32::from_gray(44));
        let header=Rect::from_min_size(bounds.min,vec2(bounds.width(),22.));
        shelf.painter().rect_filled(header,0.,Color32::from_gray(34));
        let mut top=shelf.new_child(UiBuilder::new().id_salt("shelf-header").max_rect(header.shrink2(vec2(5.,1.)))
            .layout(Layout::left_to_right(Align::Center)));
        top.set_clip_rect(shelf.clip_rect().intersect(header));
        if top.selectable_label(self.catalog.is_none(),"All").clicked() {self.catalog=None;}
        for &catalog in &self.catalogs {
            if top.selectable_label(self.catalog==Some(catalog),catalog).clicked() {self.catalog=Some(catalog);}
        }
        top.with_layout(Layout::right_to_left(Align::Center),|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Search").desired_width(124.));
        });
        shelf.advance_cursor_after_rect(header);
        let term=self.filter.trim().to_lowercase();
        let catalog=self.catalog;
        let rows=&mut self.inventory.as_mut().unwrap().1;
        ScrollArea::horizontal().id_salt("tiles").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(&mut shelf,|ui|ui.horizontal(|ui| {
                ui.add_space(4.);
                ui.spacing_mut().item_spacing.x=5.;
                for tile in rows.iter_mut().filter(|tile|catalog.is_none_or(|name|tile.catalog==Some(name))
                    && (term.is_empty() || tile.value.id_name().to_lowercase().contains(&term))) {
                    let name=tile.value.id_name();
                    let selected=name==active;
                    let (rect,response)=ui.allocate_exact_size(vec2(52.,49.),Sense::click());
                    if ui.is_rect_visible(rect) {
                        let fill=if selected {Color32::from_rgb(55,97,160)} else if response.hovered(){Color32::from_gray(80)}else{Color32::from_gray(54)};
                        ui.painter().rect(rect,3.,fill,Stroke::new(1.,Color32::from_gray(91)),StrokeKind::Inside);
                        let texture=tile.preview.get_or_insert_with(||thumbnail(tile.value)
                            .map(|image|ui.ctx().load_texture(name,image,TextureOptions::LINEAR)));
                        if let Some(texture)=texture {
                            let size=texture.size_vec2();
                            let fitted=size*(44./size.x.max(size.y));
                            ui.painter().image(texture.id(),Rect::from_center_size(rect.center(),fitted),
                                Rect::from_min_max(pos2(0.,0.),pos2(1.,1.)),Color32::WHITE);
                        }else{
                            ui.painter().with_clip_rect(rect.shrink(2.)).text(rect.center(),Align2::CENTER_CENTER,
                                name,FontId::proportional(10.),Color32::WHITE);
                        }
                    }
                    response.widget_info(||egui::WidgetInfo::selected(egui::Role::Button,true,selected,name));
                    if response.on_hover_text(name).clicked() {
                        cx.client.op("brush.asset_activate",json!({"asset_library_type":"ESSENTIALS",
                            "relative_asset_identifier":format!("{}/Brush/{name}",bundle.path)}),cx.area);
                    }
                }
            }));
    }
}
