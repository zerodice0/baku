pub(crate) mod number;

use crate::client::{Client, OpContext};
use crate::editor::Cx;
use egui::{ComboBox, DragValue, Response, Slider, Ui, vec2};
use serde_json::{Value, json};

const FIELD: &str = r#"
const resolve=addr=>{
    const o=addr[0]==='C'?C:addr[0]==='D'?D:null;
    const path=addr.slice(addr[1]==='.'?2:1);
    return path&&o?C.path_resolve.call(o,path):o;
};
const safe=(obj,k)=>{try{return obj?.[k]}catch{return undefined}};
let owner,current;
try {
    owner=resolve(params.owner);
    current=safe(owner,params.property);
} catch {return null}
if(!owner||current===undefined)return null;
const m=owner.bl_rna?.properties?.get(params.property), kind=current?.bl_rna;
const activeObject=params.owner==='C.view_layer.objects'&&params.property==='active';
const sample=Array.isArray(current)?current[0]:current;
const type=m?.type??(activeObject||kind?'POINTER':typeof sample==='boolean'?'BOOLEAN':
    typeof sample==='number'||typeof current?.toArray==='function'?'FLOAT':typeof sample==='string'?'STRING':'');
const fixed=m?.fixed_type?.identifier??(activeObject?'Object':kind?.identifier);
let collection=activeObject?'objects':undefined;
if(type==='POINTER'&&fixed){
    for(let t=kind??m?.fixed_type;t&&!collection;t=t.base)
        collection=D.bl_rna.properties.find(d=>d.type==='COLLECTION'&&d.fixed_type?.identifier===t.identifier)?.identifier;
}
if(type==='COLLECTION'||(type==='POINTER'&&!collection))return null;
const linked=owner.id_data?.library!=null && owner.id_data?.override_library==null;
const animatable=owner.__h!==undefined&&owner.id_data!=null&&m?.is_animatable!==false&&['BOOLEAN','INT','FLOAT','ENUM'].includes(type);
let decoration='';
if(!linked&&animatable){
    try{
        const id=owner.id_data, path=owner.path_from_id?.(params.property), a=id?.animation_data;
        const matching=curves=>curves&&Array.from(curves).filter(f=>f.data_path===path);
        if(path&&matching(a?.drivers)?.length)decoration='Driven';
        else if(path&&a?.action){
            const slot=a.action_slot;
            let curves=[];
            if(slot&&a.action.layers?.length){
                for(const layer of a.action.layers)for(const strip of layer.strips??[])
                    curves.push(...(matching(strip.channelbag?.(slot)?.fcurves)??[]));
            }else curves=matching(a.action.fcurves)??[];
            if(curves.length)decoration=curves.some(f=>Array.from(f.keyframe_points??[]).some(k=>Math.abs(k.co[0]-C.scene.frame_current)<1e-5))?'Keyed':'Animated';
        }
        if(!decoration&&path&&id?.override_library?.properties?.get(path))decoration='Override';
    }catch{}
}
const arr=m?.array_length>0||Array.isArray(current)||typeof current?.toArray==='function';
return {label:m?.name, description:m?.description, type, fixed, collection,
    value:type==='POINTER'?{name:current?.name??'',kind:current?.bl_rna?.identifier??fixed}:
        arr?Array.from(current):current instanceof Set?Array.from(current):current,
    array:m?.array_length, unit:m?.unit, subtype:m?.subtype,
    readonly:linked||m?.is_readonly===true||owner.is_property_readonly?.(params.property)===true,
    default:arr?m?.default_array:m?.default,
    hard_min:m?.hard_min, hard_max:m?.hard_max, soft_min:m?.soft_min, soft_max:m?.soft_max,
    step:m?.step, precision:m?.precision, animatable,
    items:m?.enum_items?.map(e=>[e.identifier,e.name,e.description]), decoration};
"#;

pub(crate) fn space(area: usize) -> String {
    format!("C.window.screen.areas[{area}].spaces[0]")
}

pub(crate) fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn visible(ui: &Ui, height: f32) -> bool {
    ui.is_rect_visible(egui::Rect::from_min_size(ui.next_widget_position(), vec2(ui.available_width(), height)))
}

pub(crate) fn busy(ui: &mut Ui, height: f32) {
    ui.allocate_space(vec2(ui.available_width(), height));
}

pub(crate) fn query<'a>(cx: &'a mut Cx<'_>, key: &str, code: &str, params: Value) -> Option<&'a Value> {
    cx.client.query(key, code, params).and_then(|result| result.as_ref().ok())
}

pub(crate) fn named(owner: &str, name: &str) -> String {
    format!("{owner}[{}]", Value::String(name.into()))
}

pub(crate) fn list(ui: &mut Ui, cx: &mut Cx<'_>, owner: &str, properties: &[&str]) {
    for &prop in properties {
        let (prop, slider) = prop.strip_suffix('~').map_or((prop, false), |p|(p,true));
        let (prop, expand) = prop.strip_suffix('+').map_or((prop, false), |p|(p,true));
        property(ui,cx,owner,prop,Options {slider,expand,..Options::default()});
    }
}

pub(crate) fn group(ui: &mut Ui, key: impl egui::AsIdSalt, title: &str, closed: bool, body: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(title).id_salt(key).default_open(!closed).show(ui, body);
}

pub(crate) fn enum_pick<'a>(ui: &mut Ui, id: &str, current: &mut &'a str, options: &[(&'a str, &str)]) -> bool {
    let previous = *current;
    ComboBox::from_id_salt(id)
        .selected_text(options.iter().find(|(id, _)| *id == previous).map_or(previous, |(_, label)| *label))
        .show_ui(ui, |ui| {
            for &(value, label) in options {
                ui.selectable_value(current, value, label);
            }
        });
    previous != *current
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Options<'a> {
    pub label: Option<&'a str>,
    pub slider: bool,
    pub expand: bool,
    /// The array element shown; writes go to `property[index]`.
    pub index: Option<usize>,
}

enum Change {
    Value(Value),
    Pointer(String),
    Op(&'static str, Value),
}

pub(crate) fn property(ui: &mut Ui, cx: &mut Cx<'_>, owner: &str, property: &str, opt: Options<'_>) {
    let h = ui.spacing().interact_size.y;
    if !visible(ui, h) {
        busy(ui, h);
        return;
    }
    let key = format!("field:{}:{owner}:{property}", cx.area);
    let params = json!({"owner": owner, "property": property});
    let data = match cx.client.query(&key, FIELD, params) {
        None => {
            busy(ui, h);
            return;
        }
        Some(Err(error)) => {
            ui.weak("Property unavailable").on_hover_text(error);
            return;
        }
        Some(Ok(Value::Null)) => {
            ui.add_enabled(false, egui::Label::new(opt.label.unwrap_or(property)));
            return;
        }
        Some(Ok(data)) => data.clone(),
    };
    widget(ui, cx, &key, owner, property, &data, opt);
}

fn widget(ui: &mut Ui, cx: &mut Cx<'_>, key: &str, owner: &str, property: &str, data: &Value, opt: Options<'_>) {
    let h = ui.spacing().interact_size.y;
    let label = opt.label.or_else(|| data["label"].as_str()).unwrap_or(property).to_owned();
    let disabled = data["readonly"] == true;
    let mut change = None;
    let menu_id = ui.make_persistent_id((key, "datablocks"));
    let mut open = ui.data_mut(|d|d.get_temp::<bool>(menu_id)).unwrap_or_default();
    let mut picker = None;
    ui.push_id(key, |ui| {
        ui.add_enabled_ui(!disabled, |ui| {
            ui.horizontal_wrapped(|ui| {
                if !label.is_empty() && (text(data, "type") != "BOOLEAN" || data["value"].is_array()) {
                    ui.label(label.as_str());
                }
                let current = &data["value"];
                let value = match text(data,"type") {
                    "BOOLEAN" if !current.is_array() => {
                        let mut v = current.as_bool().unwrap_or(false);
                        let r = ui.checkbox(&mut v, label.as_str());
                        if r.changed() { change = Some(Change::Value(v.into())); }
                        r
                    }
                    "BOOLEAN" => {
                        let array=current.as_array().map(Vec::as_slice).unwrap_or_default();
                        ui.horizontal(|ui| {
                            let mut changed=None;
                            for (i,value) in array.iter().enumerate() {
                                let mut checked=value.as_bool().unwrap_or_default();
                                let axis=["X","Y","Z","W"].get(i).copied().unwrap_or("");
                                if ui.checkbox(&mut checked,axis).changed() {
                                    changed.get_or_insert_with(||array.to_vec())[i]=checked.into();
                                }
                            }
                            if let Some(values)=changed {change=Some(Change::Value(Value::Array(values)));}
                        }).response
                    }
                    "INT" | "FLOAT" => numeric(ui, &label, data, opt.slider, &mut change),
                    "ENUM" => enumeration(ui, data, opt.expand, &mut change),
                    "STRING" => string_value(ui, &label, current.as_str().unwrap_or_default(), &mut change),
                    "POINTER" => {
                        let mut button = None;
                        if let Some(collection) = data["collection"].as_str() {
                            let name = text(current,"name");
                            let r = ui.button(if name.is_empty() { "Select…" } else {name});
                            if r.clicked() { open = !open; }
                            if open && !disabled { picker = Some(collection.to_owned()); }
                            button = Some(r);
                            if !name.is_empty() && ui.small_button("Unlink").clicked() {
                                change = Some(Change::Value(Value::Null));
                            }
                        }
                        button.unwrap_or_else(|| ui.label(text(current,"name")))
                    }
                    _ => ui.label(current.to_string()),
                };
                let value = value.on_hover_text(text(data,"description"));
                let decoration = text(data,"decoration");
                if !decoration.is_empty() || data["animatable"] == true && !disabled {
                    let title = if decoration.is_empty() { "Key" } else { decoration };
                    if ui.small_button(title).on_hover_text("Insert or delete a keyframe").clicked() && decoration != "Driven" {
                        let id = if decoration == "Keyed" { "anim.keyframe_delete_button" } else { "anim.keyframe_insert_button" };
                        change = Some(Change::Op(id,json!({"all":true})));
                    }
                }
                value.context_menu(|ui| menu(ui, data, &mut change));
            });
        });
    });
    if let Some(collection) = picker {
        let names_key = format!("{key}:choices:{collection}");
        let names = cx.client.query(&names_key, "return Array.from(D[params.collection]??[],id=>id.name)", json!({"collection":collection}));
        egui::Window::new(format!("Select {label}")).id(menu_id).open(&mut open).collapsible(false).resizable(true).show(ui.ctx(), |ui| {
            let Some(rows) = names.and_then(|r|r.as_ref().ok()).and_then(Value::as_array) else {
                ui.spinner();
                return;
            };
            let filter_id = ui.id().with("search");
            let mut filter = ui.data_mut(|data|data.get_temp::<String>(filter_id)).unwrap_or_default();
            ui.add(egui::TextEdit::singleline(&mut filter).hint_text("Search data-blocks"));
            let needle = filter.to_lowercase();
            ui.data_mut(|data|data.insert_temp(filter_id, filter));
            let names: Vec<_> = rows.iter().filter_map(Value::as_str).filter(|n|needle.is_empty()||n.to_lowercase().contains(&needle)).collect();
            egui::ScrollArea::vertical().show_rows(ui, h, names.len(), |ui, range| {
                for index in range {
                    let name = names[index];
                    if ui.selectable_label(false, name).clicked() {
                        change = Some(Change::Pointer(named(&format!("D.{collection}"), name)));
                    }
                }
            });
        });
    }
    if matches!(change, Some(Change::Pointer(_))) { open = false; }
    ui.data_mut(|d|d.insert_temp(menu_id,open));
    match change {
        Some(Change::Value(v)) if opt.index.is_some() => cx.client.edit(property,
            &format!("({owner}).{property}[{}]=params.v", opt.index.unwrap_or_default()), json!({"v": v})),
        Some(Change::Value(v)) => cx.client.set(owner, property, v),
        Some(Change::Pointer(path)) => cx.client.set_path(owner, property, &path),
        Some(Change::Op(id, args)) => cx.client.op_in(id, args, OpContext {
            area: cx.area, region: "WINDOW", exec: "EXEC_DEFAULT", members: json!({
                "button_pointer":Client::rna_path(owner),"button_prop":property,"button_prop_array_index":-1,
            }),
        }),
        None => {}
    }
}

fn string_value(ui: &mut Ui, label: &str, current: &str, change: &mut Option<Change>) -> Response {
    let id = ui.id().with("input");
    let mut input = ui.data_mut(|m| m.get_temp::<String>(id)).unwrap_or_else(|| current.to_owned());
    let response = ui.add(egui::TextEdit::singleline(&mut input).id(id).hint_text(label));
    if response.lost_focus() || (response.has_focus() && ui.input(|i|i.key_pressed(egui::Key::Enter))) {
        if input != current && !ui.input(|i|i.key_pressed(egui::Key::Escape)) {
            *change = Some(Change::Value(Value::String(input)));
        }
        ui.data_mut(|m|m.remove::<String>(id));
    } else if response.has_focus() {
        ui.data_mut(|m|m.insert_temp(id,input));
    }
    response
}

fn enumeration(ui: &mut Ui, data: &Value, expand: bool, change: &mut Option<Change>) -> Response {
    let value = &data["value"];
    let items = data["items"].as_array().map(Vec::as_slice).unwrap_or_default();
    let current = value.as_str().unwrap_or_default();
    let selected = items.iter().find(|item| item[0] == current).and_then(|item|item[1].as_str()).unwrap_or(current);
    let mut choices = |ui: &mut Ui| {
        for item in items {
            let Some(id) = item[0].as_str() else { continue };
            let name = item[1].as_str().unwrap_or(id);
            if id.is_empty() {
                ui.separator();
                continue;
            }
            if let Some(flags) = value.as_array() {
                let mut marked = flags.iter().any(|flag| flag == id);
                if ui.checkbox(&mut marked,name).changed() {
                    let next: Vec<_> = flags.iter().filter(|flag| *flag != id).cloned().chain(marked.then(|| item[0].clone())).collect();
                    *change = Some(Change::Value(Value::Array(next)));
                }
            } else {
                let r = ui.selectable_label(current == id,name);
                if r.clicked() {
                    *change = Some(Change::Value(item[0].clone()));
                    if !expand { ui.close(); }
                }
                if let Some(tip) = item[2].as_str() { r.on_hover_text(tip); }
            }
        }
    };
    if expand { ui.horizontal_wrapped(choices).response }
    else { ComboBox::from_id_salt("items").selected_text(if value.is_array() { "Options" } else {selected}).show_ui(ui,&mut choices).response }
}

fn numeric(ui: &mut Ui, label: &str, data: &Value, slider: bool, change: &mut Option<Change>) -> Response {
    let value = &data["value"];
    if let Some(array) = value.as_array() {
        let subtype = text(data,"subtype");
        if matches!(subtype,"COLOR"|"COLOR_GAMMA") && matches!(array.len(),3|4) {
            let mut rgba = [0_f32, 0., 0., 1.];
            for (out, inp) in rgba.iter_mut().zip(array) { *out = inp.as_f64().unwrap_or_default() as f32; }
            if subtype=="COLOR_GAMMA" {
                for v in &mut rgba[..3] {*v=egui::ecolor::linear_from_gamma(*v);}
            }
            let response = if array.len() == 3 {
                let mut rgb = [rgba[0], rgba[1], rgba[2]];
                let response = ui.color_edit_button_rgb(&mut rgb);
                rgba[..3].copy_from_slice(&rgb);
                response
            } else {
                ui.color_edit_button_rgba_unmultiplied(&mut rgba)
            };
            if response.changed() {
                if subtype=="COLOR_GAMMA" {
                    for v in &mut rgba[..3] {*v=egui::ecolor::gamma_from_linear(*v);}
                }
                *change = Some(Change::Value(json!(&rgba[..array.len()])));
            }
            return response;
        }
        let n = data["array"].as_u64().map_or(array.len(), |n|n as usize).min(array.len());
        return ui.horizontal_wrapped(|ui| {
            let mut result = None;
            for (i, component) in array[..n].iter().enumerate() {
                let axis = if subtype == "QUATERNION" { ["W", "X", "Y", "Z"].get(i) } else { ["X", "Y", "Z", "W"].get(i) };
                if let Some(value) = scalar(ui, component, data, false, axis.copied().unwrap_or(label), i).1 {
                    result.get_or_insert_with(|| array.clone())[i] = value;
                }
            }
            if let Some(v) = result { *change = Some(Change::Value(Value::Array(v))); }
        }).response;
    }
    let (response, v) = scalar(ui,value,data,slider,label,0);
    if let Some(v) = v { *change = Some(Change::Value(v)); }
    response
}

fn scalar(ui: &mut Ui, original: &Value, data: &Value, slider: bool, label: &str, index: usize) -> (Response, Option<Value>) {
    let integer = text(data,"type") == "INT";
    let subtype = text(data,"subtype");
    let unit = match (text(data,"unit"),subtype) {
        ("" | "NONE", "ANGLE" | "EULER") => "ROTATION",
        ("" | "NONE", "DISTANCE" | "TRANSLATION") => "LENGTH",
        ("" | "NONE", "PERCENTAGE") => "PERCENTAGE",
        (unit, _) => unit,
    };
    let scale = if unit == "ROTATION" { std::f64::consts::PI / 180.0 } else { 1.0 };
    let suffix = match unit {"ROTATION"=>"°", "PERCENTAGE"=>"%", _=>""};
    let start = original.as_f64().unwrap_or_default();
    let min = data["hard_min"].as_f64().unwrap_or(f64::MIN) / scale;
    let max = data["hard_max"].as_f64().unwrap_or(f64::MAX) / scale;
    let soft_min = data["soft_min"].as_f64().unwrap_or_default() / scale;
    let soft_max = data["soft_max"].as_f64().unwrap_or(1.) / scale;
    let id = ui.id().with(("number",index));
    let mut v = ui.data_mut(|m|m.get_temp::<f64>(id)).unwrap_or(start / scale);
    let parser = |s: &str| number::expression(s,scale,unit).map(|v|v/scale);
    let decimals = if integer {0} else {data["precision"].as_u64().unwrap_or(3) as usize};
    let response = if slider && soft_min < soft_max && soft_min.is_finite() && soft_max.is_finite() {
        ui.add(Slider::new(&mut v,soft_min..=soft_max).clamping(egui::SliderClamping::Edits)
            .max_decimals(decimals).custom_parser(parser).suffix(suffix).trailing_fill(true))
    } else {
        ui.add(DragValue::new(&mut v).range(min..=max).max_decimals(decimals)
            .speed(if integer {1.0} else {data["step"].as_f64().unwrap_or(0.01) / scale})
            .custom_parser(parser).suffix(suffix).prefix(if index > 0 {format!("{label} ")} else {String::new()}))
    }.on_hover_text(label);
    if response.dragged() || response.has_focus() && response.changed() {
        ui.data_mut(|m|m.insert_temp(id,v));
        return (response, None);
    }
    let end = response.changed() || response.drag_stopped() || response.lost_focus();
    let out = if end {
        ui.data_mut(|m|m.remove::<f64>(id));
        let v = (v * scale).clamp(min * scale, max * scale);
        (v != start).then(|| if integer {Value::from(v.round() as i64)} else {Value::from(v)})
    } else { None };
    (response, out)
}

fn menu(ui: &mut Ui, data: &Value, change: &mut Option<Change>) {
    let all = data["value"].is_array();
    let mut button = |ui: &mut Ui, title, id, args| {
        if ui.button(title).clicked() {
            *change = Some(Change::Op(id,args));
            ui.close();
        }
    };
    if data["animatable"]==true {
        button(ui,"Insert Keyframe","anim.keyframe_insert_button",json!({"all":all}));
        if matches!(text(data,"decoration"),"Keyed"|"Animated") {
            button(ui,"Delete Keyframe","anim.keyframe_delete_button",json!({"all":all}));
            button(ui,"Clear Keyframes","anim.keyframe_clear_button",json!({"all":all}));
        }
        if text(data,"decoration") == "Driven" {
            button(ui,"Delete Driver","anim.driver_button_remove",json!({"all":all}));
            button(ui,"Copy Driver","anim.copy_driver_button",json!({}));
        } else {
            button(ui,"Add Driver","anim.driver_button_add",json!({}));
            button(ui,"Paste Driver","anim.paste_driver_button",json!({}));
        }
        ui.separator();
    }
    button(ui,"Reset to Default Value","ui.reset_default_button",json!({"all":all}));
    button(ui,"Copy to Selected","ui.copy_to_selected_button",json!({"all":all}));
    button(ui,"Copy Data Path","ui.copy_data_path_button",json!({"full_path":false}));
    button(ui,"Copy Full Data Path","ui.copy_data_path_button",json!({"full_path":true}));
    if text(data,"decoration") == "Override" {
        button(ui,"Remove Library Override","ui.override_remove_button",json!({"all":all}));
    }
}

pub(crate) fn ramp(ui: &mut Ui, cx: &mut Cx<'_>, target: &str) {
    property(ui,cx,target,"color_mode",Options::default());
    property(ui,cx,target,"interpolation",Options::default());
    let h = ui.spacing().interact_size.y;
    if !visible(ui,h) { busy(ui,h); return; }
    let source = format!("const r={target};return Array.from(r.elements,e=>[e.position,e.color.toArray()])");
    let key = format!("ramp:{target}");
    let Some(elements) = query(cx,&key,&source,json!({})).and_then(Value::as_array).filter(|e|!e.is_empty()) else { busy(ui,h); return };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(),h),egui::Sense::hover());
    let mut mesh = egui::Mesh::default();
    let mut previous = None;
    for (pos,c) in std::iter::once((0., &elements[0][1])).chain(elements.iter().map(|e|(e[0].as_f64().unwrap_or_default(),&e[1])))
        .chain(std::iter::once((1.,&elements[elements.len()-1][1]))) {
        let color=egui::Color32::from_rgba_unmultiplied(
            (c[0].as_f64().unwrap_or_default().clamp(0.,1.)*255.) as u8,
            (c[1].as_f64().unwrap_or_default().clamp(0.,1.)*255.) as u8,
            (c[2].as_f64().unwrap_or_default().clamp(0.,1.)*255.) as u8,
            (c[3].as_f64().unwrap_or(1.).clamp(0.,1.)*255.) as u8);
        let x=rect.left()+rect.width()*pos as f32;
        let i=mesh.vertices.len() as u32;
        mesh.colored_vertex(egui::pos2(x,rect.top()),color);
        mesh.colored_vertex(egui::pos2(x,rect.bottom()),color);
        if let Some(j)=previous { mesh.add_triangle(j,j+1,i); mesh.add_triangle(i,i+1,j+1); }
        previous=Some(i);
    }
    ui.painter().add(egui::Shape::mesh(mesh));
    let count = elements.len();
    let mut active = ui.data_mut(|d|d.get_temp::<usize>(ui.id().with(&key))).unwrap_or_default().min(count.saturating_sub(1));
    let r = ui.add(DragValue::new(&mut active).range(0..=count.saturating_sub(1)).prefix("Stop "));
    if r.changed() { ui.data_mut(|d|d.insert_temp(ui.id().with(&key),active)); }
    if count != 0 {
        let elem = format!("{target}.elements[{active}]");
        property(ui,cx,&elem,"position",Options {slider:true,..Options::default()});
        property(ui,cx,&elem,"color",Options::default());
    }
}

pub(crate) fn curve(ui: &mut Ui, cx: &mut Cx<'_>, target: &str) {
    let h = ui.spacing().interact_size.y * 5.;
    if !visible(ui,h) { busy(ui,h); return; }
    let source = format!("return Array.from({target}.curves,c=>Array.from(c.points,p=>p.location.toArray()))");
    let key = format!("curve:{target}");
    let Some(curves) = query(cx,&key,&source,json!({})).and_then(Value::as_array) else { busy(ui,h); return };
    let mut channel=ui.data_mut(|d|d.get_temp::<usize>(ui.id().with((&key,"channel")))).unwrap_or_default().min(curves.len().saturating_sub(1));
    if curves.len()>1 && ui.add(DragValue::new(&mut channel).range(0..=curves.len()-1).prefix("Channel ")).changed() {
        ui.data_mut(|d|d.insert_temp(ui.id().with((&key,"channel")),channel));
    }
    let Some(points) = curves.get(channel).and_then(Value::as_array) else { return };
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(),h),egui::Sense::hover());
    let painter=ui.painter_at(rect);
    painter.rect_filled(rect,ui.visuals().widgets.inactive.corner_radius,ui.visuals().extreme_bg_color);
    let mut previous=None;
    for p in points {
        let at=egui::pos2(rect.left()+rect.width()*p[0].as_f64().unwrap_or_default() as f32,
            rect.bottom()-rect.height()*p[1].as_f64().unwrap_or_default() as f32);
        if let Some(last)=previous { painter.line_segment([last,at],ui.visuals().widgets.active.fg_stroke); }
        painter.circle_filled(at,3.,ui.visuals().text_color());
        previous=Some(at);
    }
    let count=points.len();
    let id=ui.id().with((&key,"point"));
    let mut selected=ui.data_mut(|d|d.get_temp::<usize>(id)).unwrap_or_default().min(count.saturating_sub(1));
    if ui.add(DragValue::new(&mut selected).range(0..=count.saturating_sub(1)).prefix("Point ")).changed() {
        ui.data_mut(|d|d.insert_temp(id,selected));
    }
    if count != 0 {
        let point = format!("{target}.curves[{channel}].points[{selected}]");
        property(ui,cx,&point,"location",Options::default());
        property(ui,cx,&point,"handle_type",Options::default());
    }
}
