use crate::editor::{Cx, Editor, Space};
use crate::fields::{self, query};
use crate::layout_data::icons;
use egui::{Align2, Color32, Rect, ScrollArea, Sense, Stroke, Ui, pos2, vec2};
use serde_json::{Value, json};
const COLUMN_UNIT: f32=20.;

const COMPONENTS: &[(&str,&str)] = &[("MESH","Mesh"),("CURVE","Curve"),("GREASEPENCIL","Grease Pencil"),
    ("POINTCLOUD","Point Cloud"),("VOLUME","Volume Grids"),("INSTANCES","Instances")];
const MESH: &[(&str,&str)] = &[("POINT","Vertex"),("EDGE","Edge"),("FACE","Face"),("CORNER","Face Corner")];
const CURVE: &[(&str,&str)] = &[("POINT","Control Point"),("CURVE","Spline")];
const POINTS: &[(&str,&str)] = &[("POINT","Point")];
const INSTANCES: &[(&str,&str)] = &[("INSTANCE","Instance")];
const GP: &[(&str,&str)] = &[("LAYER","Layer"),("CURVE","Stroke"),("POINT","Point")];
const VOLUME: &[(&str,&str)] = &[("GRID","Grid")];
const SOURCE: &[(&str,&str)] = &[("EVALUATED","Evaluated"),("ORIGINAL","Original"),("VIEWER_NODE","Viewer Node")];
const OPS: &[(&str,&str)] = &[("EQUAL","Equal"),("GREATER","Greater Than"),("LESS","Less Than")];

const TABLE: &str = r#"
const p=params,s=C.window.screen.areas[p.area]?.spaces[0];
const viewing=p.source==='VIEWER_NODE';
const viewer=viewing?s?.studio_viewer_path:null;
const ob=viewing?viewer?.object:s?.is_pinned?s.pinned_object:C.object;
const bundle=viewer?[...viewer.bundle,...viewer.geometry_bundle]:[];
const empty=(message)=>({name:ob?.name??'',length:0,columns:[],rows:[],viewer:viewer?.label,bundle,message,page:p.page});
if(!ob)return empty(viewing?'No active Geometry Nodes Viewer':'No active object');
const evaluated=p.source==='EVALUATED';
const o=evaluated?ob.evaluated_get(C.evaluated_depsgraph_get()):ob;
const comp=p.component,expected={MESH:'MESH',POINTCLOUD:'POINTCLOUD',CURVE:'CURVES',GREASEPENCIL:'GREASEPENCIL',VOLUME:'VOLUME'}[comp];
const component={MESH:'mesh',POINTCLOUD:'pointcloud',CURVE:'curves',INSTANCES:'instances',GREASEPENCIL:'grease_pencil',VOLUME:'volume'}[comp];
let valueDomain=p.valueDomain??null,domain=valueDomain??p.domain;
const readViewer=(start,end,columns,filters)=>{
    const kind=valueDomain?'value':component;
    const result=ob.evaluated_viewer_geometry(viewer.modifier,viewer.groups,viewer.node,viewer.item,
        {start,end,columns,filters,component:kind,domain,bundle:viewer.bundle,geometry_bundle:viewer.geometry_bundle,
         geometry_is_bundle:viewer.geometry_is_bundle,geometry_closure:viewer.geometry_closure,closure:viewer.closure,zones:viewer.zones});
    if(result?.value&&!valueDomain){valueDomain=Object.keys(result.value.domains)[0]??null;domain=valueDomain??domain;}
    return result?.value??result?.[kind];
};
const filterRows=p.applyFilters?Array.from(s?.row_filters??[]).filter(rule=>rule.enabled):[];
const paged=p.columns?.map(n=>n==='Viewer'?'.viewer':n);
let start=viewing&&filterRows.length?0:p.start,end=viewing&&filterRows.length?0:p.end;
if(viewing&&!ob.evaluated_viewer_geometry)return empty('Geometry Nodes Viewer evaluation is unavailable');
let g;
try {
    if(viewing)g=readViewer(start,end,paged);
    else if(ob.type===expected)g=o.data;
    else if(evaluated){
        const geometry=o.evaluated_geometry?.();
        g=comp==='INSTANCES'?geometry?.instances_pointcloud?.():geometry?.[component];
        if(comp==='INSTANCES'&&g)domain='POINT';
    }
} catch(error) {
    return empty(String(error.message??error));
}
if(!g)return empty();
const source=viewing?null:comp==='MESH'?{POINT:g.vertices,EDGE:g.edges,FACE:g.polygons,CORNER:g.loops}[domain]:
    comp==='CURVE'?domain==='CURVE'?g.curves:g.points??g.position_data:
    comp==='POINTCLOUD'?g.points??g.position_data:
    comp==='INSTANCES'?g.instances??g.points:
    comp==='GREASEPENCIL'?domain==='LAYER'?g.layers:g.layers?.active?.current_frame?.()?.drawing?.[domain==='CURVE'?'strokes':'points']:
    g.grids;
const attrs=Array.from(g.attributes??[]).filter(a=>a.domain===domain&&(p.internal||a.name==='.viewer'||!a.name.startsWith('.')));
const toValue=v=>v?.toArray?.()??v??null;
const columns=[];
const add=(name,kind,get,read)=>{if(!columns.some(c=>c.name===name))columns.push({name,kind,get,read});};
// Filtering reads a whole column: one native bulk read instead of a wrapper per element.
const bulk=(collection,field,width,Type)=>{
    if(!collection?.foreach_get)return null;
    const out=new Type(collection.length*width);
    try{collection.foreach_get(field,out);}catch{return null}
    if(width===1)return i=>Type===Uint8Array?out[i]!==0:out[i];
    return i=>Array.from(out.subarray(i*width,i*width+width));
};
const widths={FLOAT:[1,Float32Array],FLOAT2:[2,Float32Array],FLOAT_VECTOR:[3,Float32Array],FLOAT_COLOR:[4,Float32Array],
    BYTE_COLOR:[4,Float32Array],INT:[1,Int32Array],INT8:[1,Int32Array],INT32_2D:[2,Int32Array],BOOLEAN:[1,Uint8Array]};
let viewerColumns=viewing?new Map(attrs.map(a=>[a.name,a.data])):null;
const ruleColumns=filterRows.map(rule=>rule.column_name==='Viewer'?'.viewer':rule.column_name);
const viewerNames=paged?[...new Set([...paged,...ruleColumns])]:ruleColumns;
function viewerCell(name,index) {
    if(index<start||index>=end) {
        start=index-index%256;end=start+256;
        const page=readViewer(start,end,viewerNames);
        viewerColumns=new Map(page?.attributes?.filter(a=>a.domain===domain).map(a=>[a.name,a.data]));
    }
    return viewerColumns.get(name)?.[index-start]??null;
}
for(const a of attrs){
    const kind=a.data_type,
        field=({FLOAT_VECTOR:'vector',FLOAT2:'vector',INT32_2D:'value',FLOAT_COLOR:'color',BYTE_COLOR:'color',
            QUATERNION:'value',FLOAT4X4:'value'})[kind]??'value';
    if(viewing)add(a.name==='.viewer'?'Viewer':a.name,kind,i=>viewerCell(a.name,i));
    else add(a.name,kind,i=>toValue(a.data?.[i]?.[field]),widths[kind]?()=>bulk(a.data,field,...widths[kind]):null);
}
if(!viewing&&comp==='MESH'){
    if(domain==='POINT')add('position','FLOAT_VECTOR',i=>toValue(source[i]?.co),()=>bulk(source,'co',3,Float32Array));
    else if(domain==='EDGE')add('Vertices','INT32_2D',i=>toValue(source[i]?.vertices));
    else if(domain==='FACE'){
        add('Vertices','INT32',i=>source[i]?.loop_total??null);
        add('Material Index','INT',i=>source[i]?.material_index??null);
    }else if(domain==='CORNER'){
        add('Vertex','INT',i=>source[i]?.vertex_index??null);
        add('Edge','INT',i=>source[i]?.edge_index??null);
    }
}else if(!viewing&&domain==='POINT'){
    add('Position','FLOAT_VECTOR',i=>toValue(source?.[i]?.position??source?.[i]?.co??source?.[i]?.vector));
}else if(!viewing&&comp==='GREASEPENCIL'&&domain==='LAYER'){
    add('Name','STRING',i=>source?.[i]?.name??'');
}else if(!viewing&&comp==='VOLUME'){
    add('Name','STRING',i=>source?.[i]?.name??'');
    add('Data Type','STRING',i=>source?.[i]?.data_type??'');
}
const total=viewing?g.domains?.[domain]??0:source?.length??attrs[0]?.data?.length??0;
const selection=!viewing&&(ob.mode==='EDIT'&&['MESH','POINTCLOUD','CURVES'].includes(ob.type)||ob.mode==='SCULPT_CURVES'&&ob.type==='CURVES');
const originalSelected=comp==='MESH'?{POINT:ob.data?.vertices,EDGE:ob.data?.edges,FACE:ob.data?.polygons,CORNER:null}[domain]:null;
const flags=g.attributes?.get?.('.selection');
const hasSelection=p.only&&selection;
const filterTypes={
    FLOAT:'value_float',FLOAT2:'value_float2',FLOAT_VECTOR:'value_float3',FLOAT4:'value_float4',
    BYTE_COLOR:'value_color',FLOAT_COLOR:'value_color',
    INT:'value_int',INT32:'value_int',INT64:'value_int',INT8:'value_int8',
    INT16_2D:'value_int2',INT32_2D:'value_int2',INT32_3D:'value_int3',
    BOOLEAN:'value_boolean',STRING:'value_string',
};
const op=(v,rule)=>{
    const {value,operation,threshold,numeric}=rule;
    const compare=(a,b)=>operation==='GREATER'?a>b:operation==='LESS'?a<b:a===b;
    if(Array.isArray(v)){
        if(!Array.isArray(value)||v.length!==value.length)return false;
        if(operation==='EQUAL'&&numeric)
            return v.reduce((acc,a,i)=>acc+(a-value[i])**2,0)<=threshold**2;
        return v.every((a,i)=>compare(a,value[i]));
    }
    if(typeof v==='boolean'||typeof v==='string')return v===value;
    return operation==='EQUAL'&&numeric?Math.abs(v-value)<=threshold:compare(v,value);
};
const rules=filterRows.flatMap(rule=>{
    const c=columns.find(x=>x.name===rule.column_name),prop=filterTypes[c?.kind];
    if(!rule.enabled||!prop)return [];
    return [[c,{operation:rule.operation,threshold:rule.threshold,numeric:prop.startsWith('value_float')||prop==='value_color',
        value:toValue(rule[prop])}]];
});
const rows=[];
const requested=p.columns?.map(name=>columns.find(c=>c.name===name))??columns;
const push=i=>rows.push([i,...requested.map(c=>c?.get(i)??null)]);
let length=total;
const native=viewing&&!valueDomain&&rules.length?readViewer(p.start,p.end,paged,rules.map(([c,r])=>(
    {column:c.name==='Viewer'?'.viewer':c.name,operation:r.operation,threshold:r.threshold,value:r.value}))):null;
if(native?.rows){
    const data=new Map(native.attributes.filter(a=>a.domain===domain).map(a=>[a.name,a.data]));
    const read=requested.map(c=>c&&data.get(c.name==='Viewer'?'.viewer':c.name));
    native.rows.forEach((index,k)=>rows.push([index,...read.map(column=>column?.[k]??null)]));
    length=native.matched;
}else if(hasSelection||rules.length){
    length=0;
    const readers=rules.map(([col,rule])=>[col.read?.()??col.get,rule]);
    for(let i=0;i<total;i++){
        if(hasSelection&&!(originalSelected?.[i]?.select??flags?.data?.[i]?.value??false))continue;
        if(!readers.every(([read,rule])=>op(read(i),rule)))continue;
        if(length>=p.start&&length<p.end)push(i);
        if(++length>=p.end&&p.total!==undefined){length=p.total;break;}
    }
}else{
    for(let i=p.start;i<Math.min(total,p.end);i++)push(i);
}
const domainCounts=p.end===0&&(viewing?g.domains:comp==='MESH'&&{
    POINT:g.vertices.length,EDGE:g.edges.length,FACE:g.polygons.length,CORNER:g.loops.length});
return {name:ob.name,object:ob.session_uid,length,columns:columns.map(c=>[c.name,filterTypes[c.kind],c.kind]),rows,
    viewer:viewer?.label,bundle,valueDomain,page:p.page,domainCounts,
    viewerKey:p.end===0&&viewer?JSON.stringify([viewer.modifier,viewer.groups,viewer.node,viewer.item,viewer.bundle,viewer.geometry_bundle,
        viewer.geometry_is_bundle,viewer.geometry_closure,viewer.closure,viewer.zones]):null,
    layout:p.end===0?s.studio_column_layout(ob):undefined};
"#;

const SETTINGS: &str=r#"
const s=C.window.screen.areas[params.area]?.spaces[0];
return {source:s?.object_eval_state,component:s?.geometry_component_type,domain:s?.attribute_domain,
    filters:s?.use_filter,sidebar:s?.show_region_ui,selected:s?.show_only_selected,internal:s?.show_internal_attributes,pinned:s?.is_pinned};
"#;

pub struct Spreadsheet {
    space: Space,
    source: &'static str,
    component: &'static str,
    domain: &'static str,
    filters: bool,
    sidebar: bool,
    only_selected: bool,
    internal: bool,
    pinned: Option<String>,
    name: String,
    row_query: String,
    settings_revision: Option<u64>,
    columns: Vec<(String,f32)>,
    layout_serial: Option<u64>,
    resize_target: Option<Value>,
}

impl Spreadsheet {
    pub fn new(space: Space) -> Self {
        Self {space,source:"EVALUATED",component:"MESH",domain:"POINT",filters:false,sidebar:false,only_selected:false,
            internal:false,pinned:None,name:String::new(),row_query:String::new(),settings_revision:None,
            columns:Vec::new(),layout_serial:None,resize_target:None}
    }
}

impl Editor for Spreadsheet {
    fn space(&self) -> Space {self.space}

    fn body(&mut self,ui: &mut Ui,cx: &mut Cx<'_>) {
        let area=cx.area;
        self.sync_settings(cx);
        let mut params=json!({"area":area,"pin":self.pinned,"source":self.source,"component":self.component,"domain":self.domain,
            "internal":self.internal,"only":self.only_selected,"applyFilters":self.filters,"start":0,"end":0});
        let meta_key=format!("spreadsheet:{area}:columns");
        let sig=format!("{params}");
        params["page"]=json!(sig);
        let id=ui.id().with("metadata_request");
        let prior=ui.data(|m|m.get_temp::<String>(id));
        if prior.as_deref()!=Some(&sig) {
            cx.client.invalidate(&meta_key);
            ui.data_mut(|m|m.insert_temp(id,sig.clone()));
        }
        let (serial,meta)=match cx.client.query_serial(&meta_key,TABLE,params.clone()) {
            Some((serial,Ok(meta)))=>(serial,meta),
            Some((_,Err(error)))=>{ui.label(error);return;}
            None=>{ui.spinner();return;}
        };
        if meta["page"]!=sig{
            cx.client.invalidate(&meta_key);
            ui.ctx().request_repaint();
            ui.spinner();
            return;
        }
        let target=json!({"area":area,"source":self.source,"component":self.component,"domain":self.domain,
            "object":meta["object"],"viewerKey":meta["viewerKey"]});
        if self.resize_target.as_ref().is_some_and(|previous|previous!=&target){self.resize_target=None;}
        if self.layout_serial!=Some(serial)&&self.resize_target.is_none() {
            self.layout_serial=Some(serial);
            self.columns=meta["layout"].as_array().into_iter().flatten().filter_map(|row|Some((
                row[0].as_str()?.to_owned(),(row[1].as_f64()? as f32*COLUMN_UNIT).clamp(36.,16384.)
            ))).collect();
        }
        self.name=fields::text(meta,"name").to_owned();
        let metadata=meta["columns"].as_array().cloned().unwrap_or_default();
        let count=meta["length"].as_u64().unwrap_or_default() as usize;
        let message=meta["message"].as_str().map(str::to_owned);
        let domain_counts=meta["domainCounts"].clone();
        if let Some(domain)=meta["valueDomain"].as_str(){params["valueDomain"]=json!(domain);}
        let mut path=meta["viewer"].as_str().unwrap_or_default().to_owned();
        for name in meta["bundle"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !path.is_empty(){path.push_str(" / ");}
            path.push_str(name);
        }
        let side_width=154.0_f32.min(ui.available_width()*0.4);
        let side=egui::Panel::left(egui::Id::new(("spreadsheet-navigation",area))).resizable(true)
            .default_size(side_width).show_inside(ui,|ui| {
                ScrollArea::vertical().id_salt(("spreadsheet-navigation-scroll",area)).show(ui,|ui| {
                  egui::Frame::new().inner_margin(egui::Margin::symmetric(9,4)).show(ui,|ui|{
                    ui.spacing_mut().item_spacing.y=1.;
                    let owner=fields::space(area);
                    ui.horizontal(|ui| {
                        ui.add_space(16.);
                        icons::label(ui,"OBJECT_DATA",&self.name);
                        let pinned=self.pinned.is_some();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui| {
                            let icon=if pinned{"PINNED"}else{"UNPINNED"};
                            if ui.add(egui::Button::new(icons::rich(ui,icon,"")).frame_when_inactive(false))
                                .on_hover_text(if pinned{"Unpin"}else{"Pin"}).clicked(){
                                cx.client.set(&owner,"is_pinned",json!(!pinned));
                            }
                        });
                    });
                    let source=self.source;
                    let source_title=SOURCE.iter().find(|&&(id,_)|id==source).map_or(source,|&(_,name)|name);
                    egui::ComboBox::from_id_salt("spreadsheet-source").width(ui.available_width()).selected_text(source_title).show_ui(ui,|ui|{
                        for &(id,label) in SOURCE {ui.selectable_value(&mut self.source,id,label);}
                    });
                    if source!=self.source {
                        cx.client.set(&owner,"object_eval_state",json!(self.source));
                    }
                    ui.add_space(6.);
                    egui::CollapsingHeader::new("Geometry").default_open(true).show_unindented(ui,|ui| {
                        navigation_row(ui,true,"GEOMETRY_SET",if path.is_empty(){"(Geometry)"}else{&path},None);
                    });
                    ui.add_space(6.);
                    egui::CollapsingHeader::new("Domain").default_open(true).show_unindented(ui,|ui| {
                        for &(component,label) in COMPONENTS {
                            let icon=match component {
                                "MESH"=>"MESH_DATA","CURVE"=>"CURVE_DATA","POINTCLOUD"=>"POINTCLOUD_DATA",
                                "INSTANCES"=>"EMPTY_AXIS","GREASEPENCIL"=>"OUTLINER_DATA_GREASEPENCIL",_=>"VOLUME_DATA",
                            };
                            let leaf=matches!(component,"VOLUME"|"INSTANCES");
                            if navigation_row(ui,leaf&&component==self.component,icon,label,
                                (leaf&&component==self.component).then_some(count as u64))&&component!=self.component
                            {
                                self.component=component;
                                self.domain=domains(component)[0].0;
                                cx.client.set(&owner,"geometry_component_type",json!(component));
                                if self.domain!="GRID"{cx.client.set(&owner,"attribute_domain",json!(self.domain));}
                            }
                            if leaf||component!=self.component{continue;}
                            ui.indent(component,|ui|for &(domain,label) in domains(component) {
                                let icon=match domain {"POINT"=>"VERTEXSEL","EDGE"=>"EDGESEL","FACE"=>"FACESEL","CORNER"=>"FACE_CORNER",_=>""};
                                let n=domain_counts[domain].as_u64();
                                if navigation_row(ui,domain==self.domain,icon,label,n)&&domain!=self.domain {
                                    self.domain=domain;
                                    cx.client.set(&owner,"attribute_domain",json!(domain));
                                }
                            });
                        }
                    });
                  });
                });
            });
        cx.register_region("CHANNELS",side.response.rect);
        if self.sidebar {
            let width=260.0_f32.min(ui.available_width()*0.45);
            let pane=egui::Panel::right(egui::Id::new(("spreadsheet-filters",area))).resizable(true)
                .default_size(width).show_inside(ui,|ui|self.filter_controls(ui,cx,&metadata));
            cx.register_region("UI",pane.response.rect);
        }
        let columns=&mut self.columns;
        let exists=|name:&str|metadata.iter().any(|c|c[0]==name);
        for col in &metadata {
            let Some(name)=col[0].as_str() else {continue;};
            let kind=col[2].as_str().unwrap_or_default();
            if !columns.iter().any(|(column,_)|column==name){columns.push((name.to_owned(),default_width(kind)));}
        }
        let visible_columns:Vec<_>=columns.iter().enumerate().filter(|(_, (name,_))|exists(name)).collect();
        if visible_columns.is_empty()||count==0 {
            if !ui.input(|i|i.pointer.primary_down())&&self.resize_target.take().is_some(){self.layout_serial=None;}
            ui.weak(message.as_deref().unwrap_or("No rows"));return;
        }
        egui::Panel::bottom(egui::Id::new(("spreadsheet-footer",area))).resizable(false)
            .show_separator_line(false).show_inside(ui,|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center),|ui| {
                    ui.weak(format!("Rows: {count}  |  Columns: {}",visible_columns.len()));
                });
            });
        let row_height=crate::theme::UNIT;
        let header_height=row_height*1.1;
        let index_width=15.+ui.painter().layout_no_wrap("0".repeat((count-1).to_string().len()),
            egui::TextStyle::Body.resolve(ui.style()),Color32::WHITE).size().x;
        ui.spacing_mut().item_spacing=vec2(0.,0.);
        params["total"]=json!(count);
        let mut change=None;
        let mut fit=None;
        let mut save=self.resize_target.is_some()&&!ui.input(|i|i.pointer.primary_down());
        ScrollArea::horizontal().id_salt(("spreadsheet-columns",area)).show_viewport(ui,|ui,view| {
            let gap=ui.spacing().item_spacing.x;
            let offset=index_width+gap;
            let mut x=offset;
            let mut leading=0.;
            let mut shown=Vec::new();
            for &(index,(name,width)) in &visible_columns {
                let end=x+width+gap;
                if end<view.left(){leading=end-offset;}
                else if x<=view.right(){
                    let kind=metadata.iter().find(|c|c[0]==name.as_str()).and_then(|c|c[2].as_str()).unwrap_or_default();
                    shown.push((index,name.as_str(),*width,kind));
                }
                x=end;
            }
            ui.set_min_width(x);
            ui.horizontal(|ui| {
                cell(ui,index_width,header_height,"",Align2::RIGHT_CENTER);
                if leading>0. {ui.add_space((leading-gap).max(0.));}
                for &(index,name,width,_) in &shown {
                    let r=cell(ui,width,header_height,name,Align2::CENTER_CENTER);
                    let grip=egui::Rect::from_min_max(egui::pos2(r.rect.right()-5.,r.rect.top()),r.rect.max);
                    let resize=ui.interact(grip,r.id.with("resize"),egui::Sense::click_and_drag())
                        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
                    if resize.double_clicked(){fit=Some(index);}
                    else if resize.dragged(){change=Some(ColumnChange::Width(index,(width+ui.input(|i|i.pointer.delta().x)).clamp(36.,16384.)));}
                    else if resize.drag_stopped()&&self.resize_target.is_some(){save=true;}
                    else{
                        r.dnd_set_drag_payload((area,index));
                        if let Some(from)=r.dnd_release_payload::<(usize,usize)>().filter(|from|from.0==area&&from.1!=index) {
                            change=Some(ColumnChange::Move(from.1,index));
                        }
                    }
                }
            });
            ScrollArea::vertical().id_salt(("spreadsheet-rows",area)).show_rows(ui,row_height,count,|ui,range| {
                params["start"]=json!(range.start);
                params["end"]=json!(range.end);
                params["columns"]=json!(shown.iter().map(|(_,name,_,_)|name).collect::<Vec<_>>());
                let key=format!("spreadsheet:{area}:rows");
                params.as_object_mut().unwrap().remove("page");
                let page=params.to_string();
                if page!=self.row_query {
                    cx.client.invalidate(&key);
                    self.row_query.clone_from(&page);
                }
                params["page"]=json!(page);
                let Some(value)=query(cx,&key,TABLE,params) else{ui.spinner();return;};
                if value["page"]!=page{
                    cx.client.invalidate(&key);
                    ui.ctx().request_repaint();
                    ui.spinner();
                    return;
                }
                let Some(rows)=value["rows"].as_array() else{return;};
                for (i,row) in rows.iter().filter_map(Value::as_array).enumerate() {
                    let sat=ui.next_widget_position();
                    if (range.start+i)%2==1 {
                        ui.painter().rect_filled(Rect::from_min_size(sat,vec2(x,row_height)),0.,Color32::from_white_alpha(3));
                    }
                    ui.horizontal(|ui| {
                        cell(ui,index_width,row_height,&display(&row[0]),Align2::RIGHT_CENTER);
                        if leading>0. {ui.add_space((leading-gap).max(0.));}
                        for (v,(_,_,width,kind)) in row[1..].iter().zip(&shown) {value_cell(ui,*width,row_height,v,kind);}
                    });
                }
                // Fit the double-clicked column to its name and the loaded page of values.
                if let Some(index)=fit&&let Some(at)=shown.iter().position(|&(i,_,_,_)|i==index) {
                    let font=egui::TextStyle::Body.resolve(ui.style());
                    let measure=|text:&str|ui.painter().layout_no_wrap(text.to_owned(),font.clone(),egui::Color32::WHITE).size().x;
                    let width=rows.iter().filter_map(Value::as_array).map(|row|measure(&display(&row[at+1])))
                        .fold(measure(shown[at].1).max(default_width(shown[at].3)),f32::max);
                    change=Some(ColumnChange::Width(index,(width+2.*ui.spacing().button_padding.x).clamp(36.,16384.)));
                    save=true;
                    fit=None;
                }
            });
        });
        match change {
            Some(ColumnChange::Width(index,width))=>{
                columns[index].1=width;
                if self.resize_target.is_none(){self.resize_target=Some(target.clone());}
            }
            Some(ColumnChange::Move(from,to))=>{let column=columns.remove(from);columns.insert(to,column);save=true;}
            None=>{}
        }
        if save {
            let mut settings=self.resize_target.take().unwrap_or(target);
            settings["columns"]=json!(columns.iter().map(|(name,width)|(name,width/COLUMN_UNIT)).collect::<Vec<_>>());
            cx.client.edit("Set Spreadsheet Columns",r#"
const s=C.window.screen.areas[params.area]?.spaces[0];
const viewing=params.source==='VIEWER_NODE';
const viewer=viewing?s?.studio_viewer_path:null;
const ob=viewing?viewer?.object:s?.is_pinned?s.pinned_object:C.object;
const viewerKey=viewer?JSON.stringify([viewer.modifier,viewer.groups,viewer.node,viewer.item,viewer.bundle,viewer.geometry_bundle,
    viewer.geometry_is_bundle,viewer.geometry_closure,viewer.closure,viewer.zones]):null;
if(!s||!ob||ob.session_uid!==params.object||viewerKey!==params.viewerKey||s.object_eval_state!==params.source||
    s.geometry_component_type!==params.component||params.domain!=='GRID'&&s.attribute_domain!==params.domain)
    throw Error('Spreadsheet data source changed');
s.studio_column_layout(ob,params.columns);
"#,settings);
        }
    }
}

enum ColumnChange { Width(usize,f32), Move(usize,usize) }

impl Spreadsheet {
    fn sync_settings(&mut self,cx: &mut Cx<'_>) {
        let revision=cx.client.revision();
        if self.settings_revision==Some(revision){return;}
        let area=cx.area;
        let Some((version,Ok(s)))=cx.client.query_versioned(&format!("spreadsheet:{area}:settings"),SETTINGS,json!({"area":area})) else{return;};
        if revision!=version{return;}
        self.settings_revision=Some(version);
        if let Some(&(source,_))=SOURCE.iter().find(|&&(key,_)|key==fields::text(s,"source")) {self.source=source;}
        if let Some(&(component,_))=COMPONENTS.iter().find(|&&(key,_)|key==fields::text(s,"component")) {self.component=component;}
        if self.component=="VOLUME" {self.domain="GRID";}
        else if let Some(&(domain,_))=domains(self.component).iter().find(|&&(key,_)|key==fields::text(s,"domain")) {self.domain=domain;}
        else {self.domain=domains(self.component)[0].0;}
        self.filters=s["filters"]==true;
        self.sidebar=s["sidebar"]==true;
        self.only_selected=s["selected"]==true;
        self.internal=s["internal"]==true;
        if s["pinned"]==true {self.pinned.get_or_insert_with(||self.name.clone());}
        else {self.pinned=None;}
    }

    fn filter_controls(&mut self,ui: &mut Ui,cx: &mut Cx<'_>,columns: &[Value]) {
        let area=cx.area;
        let root=fields::space(area);
        let Some(rules)=query(cx,&format!("spreadsheet:{area}:rules"),
            "return Array.from(C.window.screen.areas[params.area].spaces[0].row_filters,r=>[r.column_name,r.operation,r.enabled])",
            json!({"area":area})).and_then(Value::as_array).cloned() else {ui.spinner();return;};
        for (i, rule) in rules.iter().enumerate() {
            let owner=format!("{root}.row_filters[{i}]");
            ui.push_id(i,|ui| {
                let mut on=rule[2]==true;
                let column=rule[0].as_str().unwrap_or_default();
                let mut op=rule[1].as_str().unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(&mut on,"Use").changed(){cx.client.set(&owner,"enabled",json!(on));}
                    egui::ComboBox::from_id_salt("filter_column").selected_text(if column.is_empty(){"Column"}else{column}).show_ui(ui,|ui| {
                        for name in columns.iter().filter(|c|c[1].is_string()).filter_map(|c|c[0].as_str()) {
                            if ui.selectable_label(column==name,name).clicked(){cx.client.set(&owner,"column_name",json!(name));ui.close();}
                        }
                    });
                    if ui.small_button("Remove").clicked(){cx.client.op("spreadsheet.remove_row_filter_rule",json!({"index":i}),area);}
                });
                let property=columns.iter().find(|c|c[0]==column).and_then(|c|c[1].as_str());
                if let Some(property)=property {
                    ui.add_enabled_ui(on,|ui| {
                        if !matches!(property,"value_boolean"|"value_string")
                            && fields::enum_pick(ui,"filter_operation",&mut op,OPS)
                        {cx.client.set(&owner,"operation",json!(op));}
                        fields::property(ui,cx,&owner,property,fields::Options {label:Some("Value"),..Default::default()});
                        if op=="EQUAL"&&(property.starts_with("value_float")||property=="value_color") {
                            fields::property(ui,cx,&owner,"threshold",fields::Options {label:Some("Threshold"),..Default::default()});
                        }
                    });
                }
            });
        }
        if ui.button("Add Filter").clicked(){cx.client.op("spreadsheet.add_row_filter_rule",json!({}),area);}
    }
}

fn domains(component: &str) -> &'static [(&'static str,&'static str)] {
    match component {"MESH"=>MESH,"CURVE"=>CURVE,"INSTANCES"=>INSTANCES,"GREASEPENCIL"=>GP,"VOLUME"=>VOLUME,_=>POINTS}
}

fn navigation_row(ui: &mut Ui, selected: bool, icon: &str, label: &str, count: Option<u64>) -> bool {
    let atoms=icons::rich(ui,icon,label);
    let mut button=egui::Button::selectable(selected,atoms).frame_when_inactive(selected)
        .min_size(vec2(ui.available_width(),crate::theme::UNIT)).truncate();
    if let Some(n)=count{button=button.right_text(n.to_string());}
    ui.add(button).clicked()
}

fn vector_len(kind: &str) -> usize {
    match kind {"FLOAT2" | "INT32_2D"=>2,"FLOAT_VECTOR" | "INT32_3D"=>3,
        "FLOAT_COLOR" | "BYTE_COLOR" | "QUATERNION"=>4,_=>0}
}

fn default_width(kind: &str) -> f32 {
    let len=vector_len(kind);
    if len>0 {(3*len) as f32*COLUMN_UNIT}
    else if kind=="BOOLEAN" {2.*COLUMN_UNIT}
    else if matches!(kind,"FLOAT"|"INT"|"INT8"|"INT32") {3.*COLUMN_UNIT}
    else {6.*COLUMN_UNIT}
}

fn cell(ui: &mut Ui,width: f32,height: f32,text: &str,align: Align2) -> egui::Response {
    let (rect,r)=ui.allocate_exact_size(vec2(width,height),Sense::drag());
    paint_cell(ui,rect,text,align);
    ui.painter().vline(rect.right()-0.5,rect.y_range(),Stroke::new(1.,Color32::from_black_alpha(44)));
    r
}

fn paint_cell(ui: &Ui,rect: Rect,text: &str,align: Align2) {
    let inner=rect.shrink2(vec2(3.,0.));
    let paint=ui.painter().with_clip_rect(inner.intersect(ui.clip_rect()));
    paint.text(align.pos_in_rect(&inner),align,text,egui::TextStyle::Body.resolve(ui.style()),ui.visuals().text_color());
}

fn value_cell(ui: &mut Ui,width: f32,height: f32,value: &Value,kind: &str) {
    let (rect,response)=ui.allocate_exact_size(vec2(width,height),Sense::hover());
    let len=vector_len(kind);
    if len>0 && let Some(parts)=value.as_array() {
        let segment=width/len as f32;
        for (i,component) in parts.iter().take(len).enumerate() {
            let cell=Rect::from_min_size(pos2(rect.left()+segment*i as f32,rect.top()),vec2(segment,height));
            let text=if kind.starts_with("INT"){display(component)}
                else{component.as_f64().map_or_else(String::new,|n|format!("{n:.3}"))};
            paint_cell(ui,cell,&text,Align2::RIGHT_CENTER);
        }
        if response.hovered(){response.on_hover_text(display(value));}
    }else if let Some(on)=value.as_bool() {
        if let Some(image)=icons::image(ui,if on{"CHECKBOX_HLT"}else{"CHECKBOX_DEHLT"}){
            image.paint_at(ui,Rect::from_center_size(rect.center(),vec2(16.,16.)));
        }
    }else{
        let number=value.is_number();
        let text=if kind=="FLOAT" {value.as_f64().map_or_else(String::new,|n|format!("{n:.3}"))}
            else{display(value)};
        paint_cell(ui,rect,&text,if number{Align2::RIGHT_CENTER}else{Align2::LEFT_CENTER});
        if response.hovered(){response.on_hover_text(text);}
    }
    ui.painter().vline(rect.right()-0.5,rect.y_range(),Stroke::new(1.,Color32::from_black_alpha(44)));
}

fn display(value: &Value) -> String {
    match value {
        Value::Null=>String::new(),
        Value::String(s)=>s.clone(),
        Value::Array(v)=>v.iter().map(display).collect::<Vec<_>>().join(", "),
        Value::Number(n) if n.is_f64()=>format!("{:.5}",n.as_f64().unwrap_or_default()),
        _=>value.to_string(),
    }
}
