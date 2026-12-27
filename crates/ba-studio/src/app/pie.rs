use crate::layout_data::pie::Pick;
use crate::theme;
use egui::{Align2,Color32,Context,Id,Key,Pos2,Rect,Sense,Stroke,Ui,UiBuilder,Vec2,pos2,vec2};

pub(super) type Choice=Option<(String,Pick)>;

const DIAGONAL:f32=std::f32::consts::FRAC_1_SQRT_2;
const DIRECTIONS:[Vec2;8]=[vec2(-1.,0.),vec2(1.,0.),vec2(0.,1.),vec2(0.,-1.),
    vec2(-DIAGONAL,-DIAGONAL),vec2(DIAGONAL,-DIAGONAL),vec2(-DIAGONAL,DIAGONAL),vec2(DIAGONAL,DIAGONAL)];
const KEYS:[Key;8]=[Key::Num4,Key::Num6,Key::Num2,Key::Num8,Key::Num7,Key::Num9,Key::Num1,Key::Num3];
const NUMBERS:[&str;8]=["4","6","2","8","7","9","1","3"];

fn shading_icon(pick: &Pick) -> &str {
    match pick {
        Pick::Write(write) if write.property=="type" && write.owner.ends_with(".shading")=>match write.value.as_str(){
            Some("WIREFRAME")=>"SHADING_WIRE",Some("SOLID")=>"SHADING_SOLID",
            Some("MATERIAL")=>"SHADING_TEXTURE",Some("RENDERED")=>"SHADING_RENDERED",_=>"",
        },
        _=>"",
    }
}

pub(super) fn show(ctx:&Context,id:&str,title:&str,anchor:Option<Pos2>,radius:f32,trigger:Option<&str>,page:&mut usize,
    mut choices:Vec<Choice>,shading:&str,mut custom:impl FnMut(&mut Ui,usize))->(Option<Pick>,bool){
    let available=ctx.content_rect();
    if !available.is_positive(){return (None,true);}
    let radius=radius.min(available.height()*0.24).min(available.width()*0.32);
    let size=vec2((2.*radius+312.).min(available.width()),(2.*radius+40.).min(available.height()));
    let origin=anchor.unwrap_or(available.center());
    let half=size*0.5;
    let center=origin.clamp(available.min+half,available.max-half);
    let modal_id=Id::new(("studio.pie",id));
    let area=egui::Area::new(modal_id).kind(egui::UiKind::Modal).sense(Sense::hover())
        .order(egui::Order::Foreground).fixed_pos(center-half).constrain(false);
    let modal=egui::Modal::new(modal_id).area(area).backdrop_color(Color32::TRANSPARENT).frame(egui::Frame::NONE);
    let start=(*page).min(choices.len());
    let more=choices.len()-start>8;
    let count=if more{8}else{choices.len()-start};
    let language=theme::Translations::get(ctx);
    let response=modal.show(ctx,|ui|{
        let (rect,_)=ui.allocate_exact_size(size,Sense::hover());
        let center=rect.center();
        let (pointer,pressed,confirm,number,cancel)=ui.input(|input|{
            let released=trigger.is_some_and(|trigger|input.events.iter().any(|event|{
                crate::keymap::Stroke::event(event,"").is_some_and(|stroke|stroke.state=="RELEASE"&&stroke.key==trigger)
            }));
            (input.pointer.hover_pos(),input.pointer.primary_clicked(),input.key_pressed(Key::Enter)||released,
                KEYS.iter().position(|&key|input.key_pressed(key)),input.pointer.secondary_clicked())
        });
        let direction=pointer.map(|p|p-center).filter(|v|v.length_sq()>24.*24.)
            .and_then(|v|DIRECTIONS.iter().enumerate().max_by(|(_,a),(_,b)|a.dot(v).total_cmp(&b.dot(v))).map(|(i,_)|i));
        let mut selected=number.or_else(||if pressed||confirm{direction}else{None});
        let font=egui::TextStyle::Button.resolve(ui.style());
        let label=language.as_ref().map_or(title,|lang|lang.message("",title));
        ui.painter().circle_stroke(center,15.5,Stroke::new(7.,Color32::from_black_alpha(168)));
        ui.painter().text(center-vec2(0.,30.),Align2::CENTER_CENTER,label,font.clone(),ui.visuals().weak_text_color());
        for i in 0..count {
            let label=if more&&i==7{"More…"}else if let Some((label,_))=&choices[start+i]{label}else{continue;};
            let label=language.as_ref().map_or(label,|lang|lang.message("",label));
            let dir=DIRECTIONS[i];
            let text=ui.painter().layout_no_wrap(label.to_owned(),font.clone(),ui.visuals().text_color());
            let slot_width=if dir.x==0. {rect.width()}else{((rect.width()*0.5)-dir.x.abs()*radius).max(0.)};
            let height=theme::UNIT*1.5;
            let icon=choices[start+i].as_ref().map_or("",|(_,pick)|shading_icon(pick));
            let width=(text.size().x+42.+if icon.is_empty(){0.}else{20.}).min(slot_width);
            let mut position=center+dir*radius;
            if dir.x!=0. {position.x+=dir.x.signum()*width*0.5;}
            if dir.y.abs()>0.99 {position.y+=dir.y*height*0.5;}
            let bounds=Rect::from_center_size(pos2(position.x,position.y),vec2(width,height));
            if !(more&&i==7) && let Some((_,Pick::Draw(slot)))=&choices[start+i] {
                // A column or box in a slot keeps its own layout, grown from the slot.
                let size=vec2(slot_width.min(theme::UNIT*11.0),rect.height()*0.45);
                let corner=pos2(position.x-size.x*0.5,if dir.y<0.0{position.y-size.y+height*0.5}else{position.y-height*0.5});
                let mut child=ui.new_child(UiBuilder::new().id_salt(("pie-slot",i)).max_rect(Rect::from_min_size(corner,size)));
                custom(&mut child,*slot);
                continue;
            }
            let active=choices[start+i].as_ref().is_some_and(|(_,pick)|matches!(pick,Pick::Write(write)
                if !shading.is_empty()&&!icon.is_empty()&&write.value==shading));
            let atoms=crate::layout_data::icons::rich(ui,icon,label);
            let button=egui::Button::new(atoms).shortcut_text(NUMBERS[i]).truncate().selected(direction==Some(i)||active)
                .fill(if direction==Some(i)||active{ui.visuals().selection.bg_fill}else{Color32::from_gray(0x18)});
            if ui.put(bounds,button).clicked(){selected=Some(i);}
        }
        (selected.filter(|&i|i<count),cancel||pressed&&direction.is_none()&&selected.is_none())
    });
    if let Some(index)=response.inner.0 {
        if more&&index==7 {*page=start+7;return (None,false);}
        if matches!(choices[start+index],Some((_,Pick::Draw(_)))){return (None,false);}
        if let Some((_,pick))=choices[start+index].take(){return (Some(pick),true);}
    }
    (None,response.inner.1||response.should_close())
}
