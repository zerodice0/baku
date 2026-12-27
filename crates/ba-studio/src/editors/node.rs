use crate::canvas::{Canvas,Spatial,VIEW_POINT,View,point,script,xy};
use crate::canvas::node_inventory::{Asset,Inventory,Thumbnails};
use crate::canvas::regions::{self, Regions};
use crate::editor::{Cx, Editor, Space};
use crate::editors::image::Pixels;
use egui::{Align, Align2, Color32, ColorImage, FontId, Key, PointerButton, Pos2, Rect, ScrollArea, Stroke, StrokeKind,
    TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2};
use serde_json::{Value, json};
use std::{collections::HashMap,path::{Path,PathBuf}};
use std::sync::{Arc, LazyLock};

mod appearance;
use appearance::{SocketShape, chevron, socket_color};
mod retained;
mod wire;
mod zone;
use wire::{Wire,wire_points};

const TREE: &str = r#"
function tree_path() {return s.path.values().map(p=>[p.node_tree?.name,p.name]);}
function node_tree() {
    if(s.edit_tree)return s.edit_tree;
    if(s.pin&&s.node_tree)return s.node_tree;
    if(s.tree_type==='CompositorNodeTree')return s.node_tree_sub_type==='SCENE'?C.scene.compositing_node_group:s.node_tree;
    if(s.tree_type==='GeometryNodeTree')return s.node_tree_sub_type==='MODIFIER'
        ? (C.object?.modifiers?.active?.type==='NODES'?C.object.modifiers.active:C.object?.modifiers?.values().find(m=>m.type==='NODES'))?.node_group
        :s.node_tree;
    if(s.tree_type==='ShaderNodeTree')return s.shader_type==='WORLD'?C.scene.world?.node_tree:
        s.shader_type==='LINESTYLE'?C.line_style?.node_tree:
        C.object?.type==='LIGHT'?C.object.data?.node_tree:C.object?.active_material?.node_tree;
    if(s.tree_type==='TextureNodeTree'){
        const brush=C.object?.mode==='SCULPT'?C.tool_settings.sculpt?.brush:C.tool_settings.image_paint?.brush;
        return (s.texture_type==='LINESTYLE'?C.line_style?.active_texture:brush?.texture)?.node_tree??s.node_tree;
    }
    return s.node_tree;
}
"#;
static READ: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}
const t=node_tree(), nodes=t?.nodes.values()??[], links=t?.links.values()??[];
const indexes=new Map(nodes.map((n,i)=>[n.__h,i]));
const linked=new Set(),visibility=new Map();
function hidden(p) {{
    let value=visibility.get(p.__h);
    if(value===undefined){{value=p.hide||p.is_unavailable;visibility.set(p.__h,value);}}
    return value;
}}
const wires=links.map(l=>{{
    const a=l.from_socket,b=l.to_socket;
    linked.add(b.__h);
    return [indexes.get(l.from_node.__h),a.identifier,indexes.get(l.to_node.__h),b.identifier,
        l.is_muted,l.is_valid===false,l.multi_input_sort_id,hidden(a)||hidden(b)];
}});
function socket(p,outputValue,transformMode,transformMenu=false) {{
    const identifier=p.identifier, idname=p.bl_idname, type=p.type;
    const transformHidden=transformMode!=null&&(identifier==='Transform'?!transformMode:
        transformMode&&(identifier==='Translation'||identifier==='Rotation'||identifier==='Scale'));
    const hide=hidden(p)||!!transformHidden;
    const value=!hide&&(outputValue??(!linked.has(p.__h)&&!p.hide_value))?read(()=>vec(p.default_value)):null;
    const plain=typeof value==='number'||typeof value==='boolean'||typeof value==='string'||Array.isArray(value);
    let choices=null;
    if(type==='MENU'&&plain) {{
        choices=Array.from(read(()=>enumItems(p,'default_value'))??[],item=>[item.identifier,item.name]);
        if(transformMenu&&!choices.length)choices=[['COMPONENTS','Components'],['MATRIX','Matrix']];
    }}
    return [identifier,p.name,type,hide,p.is_multi_input,plain?value:null,p.display_shape,
        idname?.includes('Direction')===true,idname?.endsWith('Factor')===true,choices,transformMenu];
}}
const operations=new Map();
function title(n,type,name,label,group) {{
    if(label)return label;
    if(group)return group;
    if(type==='CompositorNodeImage'&&n.image)return n.image.name;
    if(type==='NodeGroupInput')return 'Group Input';
    if(type==='NodeGroupOutput')return 'Group Output';
    const operation=read(()=>n.operation);
    if(operation!=null) {{
        let titles=operations.get(type);
        if(!titles) {{
            titles=new Map(Array.from(read(()=>enumItems(n,'operation'))??[],p=>[p.identifier,p.name]));
            operations.set(type,titles);
        }}
        if(titles.has(operation))return titles.get(operation);
    }}
    return n.bl_label||name;
}}
function inputs(n,type) {{
    const input=n.inputs;
    const mode=type==='GeometryNodeTransform'?input.get('Mode'):null;
    const matrix=mode&&!mode.is_linked?String(mode.default_value).toUpperCase()==='MATRIX':null;
    const modeHandle=mode?.__h;
    return input.values().map(p=>socket(p,null,matrix,modeHandle!=null&&p.__h===modeHandle));
}}
function enumItems(n,key) {{
    return n.bl_rna.properties.get(key)?.enum_items;
}}
function drawOptions(n,type) {{
    let fields;
    switch(type){{
        case 'ShaderNodeOutputMaterial':case 'ShaderNodeOutputWorld':case 'ShaderNodeOutputLight':
            fields=['target']; break;
        case 'ShaderNodeMath':case 'CompositorNodeMath':case 'TextureNodeMath':
            fields=['operation','use_clamp']; break;
        case 'ShaderNodeVectorMath':
            fields=['operation']; break;
        case 'ShaderNodeMix':
            fields=['data_type',...(n.data_type==='VECTOR'?['factor_mode']:[]),
                ...(n.data_type==='RGBA'?['blend_type','clamp_result']:[]),'clamp_factor']; break;
        case 'ShaderNodeOutputLineStyle':case 'ShaderNodeMixRGB':case 'CompositorNodeMixRGB':case 'TextureNodeMixRGB':
            fields=['blend_type','use_clamp']; break;
        case 'ShaderNodeSeparateColor':case 'ShaderNodeCombineColor':case 'CompositorNodeSeparateColor':case 'CompositorNodeCombineColor':
            fields=['mode']; break;
        case 'ShaderNodeTexNoise':
            fields=['noise_dimensions','noise_type',...(n.noise_type==='FBM'?['normalize']:[])]; break;
        case 'ShaderNodeTexImage':
            fields=['image','interpolation','projection',...(n.projection==='BOX'?['projection_blend']:[]),'extension']; break;
        case 'ShaderNodeTexEnvironment':
            fields=['image','interpolation','projection']; break;
        case 'ShaderNodeUVAlongStroke':fields=['use_tips']; break;
        case 'TextureNodeOutput':fields=['filepath']; break;
        case 'ShaderNodeTexSky':
            fields=['sky_type',...(['PREETHAM','HOSEK_WILKIE'].includes(n.sky_type)
                ?['sun_direction','turbidity',...(n.sky_type==='HOSEK_WILKIE'?['ground_albedo']:[])]
                :['sun_disc',...(n.sun_disc?['sun_size','sun_intensity']:[]),'sun_elevation','sun_rotation',
                    'altitude','air_density','aerosol_density','ozone_density'])]; break;
        case 'CompositorNodeImage':
            fields=['image',...(n.image?['image.source',
                ...(['SEQUENCE','MOVIE'].includes(n.image.source)?['frame_duration','frame_start','frame_offset','use_cyclic','use_auto_refresh']:[]),
                ...(n.has_layers?['layer']:[]),'image.colorspace_settings.name',
                ...(n.image.source!=='GENERATED'?['image.alpha_mode']:[])]:[])];break;
        case 'TextureNodeImage':fields=['image']; break;
        default:return null;
    }}
    return fields.flatMap(key=>{{
        const path=key.split('.'),field=path.pop();
        const owner=path.reduce((owner,part)=>owner?.[part],n);
        const value=owner?.[field],prop=owner?.bl_rna?.properties.get(field);
        if(!prop)return [];
        if(key==='image')return [[key,prop.name,value?.name??'',D.images.keys().map(name=>[name,name]),true]];
        const label=key==='image.colorspace_settings.name'?'Color Space':prop.name;
        return [[key,label,vec(value),Array.from(prop.enum_items??[],item=>[item.identifier,item.name]),false,prop.subtype]];
    }});
}}
const declarations=new Map();
function panels(n,type,group) {{
    if(!group&&type!=='ShaderNodeBsdfPrincipled')return null;
    const states=new Map(Array.from(n.panel_states??[],row=>[row.identifier,row.is_collapsed]));
    if(!group)return [
        [9,'Diffuse','Diffuse Roughness'],
        [11,'Subsurface','Subsurface Weight','Subsurface Radius','Subsurface Scale','Subsurface IOR','Subsurface Anisotropy'],
        [18,'Specular','Specular IOR Level','Specular Tint','Anisotropic','Anisotropic Rotation','Tangent'],
        [25,'Transmission','Transmission Weight','Transmission Dispersion Scale','Transmission Dispersion Abbe Number'],
        [29,'Coat','Coat Weight','Coat Roughness','Coat IOR','Coat Tint','Coat Normal'],
        [35,'Sheen','Sheen Weight','Sheen Roughness','Sheen Tint'],
        [39,'Emission','Emission Color','Emission Strength'],
        [42,'Thin Film','Thin Film Thickness','Thin Film IOR'],
    ].map(([id,title,...sockets])=>({{id,title,sockets,collapsed:states.get(id)??true}}));
    let rows=declarations.get(group.name);
    if(!rows) {{
        const items=group.interface.items_tree.values();
        const sockets=new Map();
        for(const item of items) {{
            const parent=item.parent?.persistent_uid;
            if(item.item_type!=='SOCKET'||item.in_out==='OUTPUT'||parent==null)continue;
            if(!sockets.has(parent))sockets.set(parent,[]);
            sockets.get(parent).push(item.identifier);
        }}
        rows=items.filter(item=>item.item_type==='PANEL').map(item=>({{id:item.persistent_uid,
            parent:item.parent?.persistent_uid,title:item.name,closed:item.default_closed,sockets:sockets.get(item.persistent_uid)??[]}}));
        declarations.set(group.name,rows);
    }}
    if(!rows.length)return null;
    return rows.map(row=>({{...row,collapsed:states.get(row.id)??row.closed}}));
}}
const active=t?.nodes.active;
const overlay=s.overlay??s;
const timing=overlay.show_timing;
const treeKind=s.tree_type??t?.bl_idname;
const preview=['CompositorNodeTree','ShaderNodeTree','TextureNodeTree'].includes(t?.bl_idname);
const groups=bpy.data.node_groups.values().filter(g=>g.bl_idname===treeKind&&g.name!==t?.name&&!g.name.startsWith('.'));
return {{tree:t?.name, kind:treeKind, readonly:!!t?.library,
   path:read(tree_path), view:read(()=>s.studio_view_bounds()), shader:s.shader_type, subtype:s.node_tree_sub_type,
   engine:C.engine, light:s.id_from?.type==='LIGHT'||C.object?.type==='LIGHT',
   show_path:overlay.show_context_path===true, owner:read(()=>[C.object?.name,C.object?.data?.name,s.id?.name]),
   active:indexes.get(active?.__h), overlays:overlay.show_overlays, timing, wires:overlay.show_wire_color,
   backdrop:s.show_backdrop,
   sidebar:s.show_region_ui, toolbar:s.show_region_toolbar, shelf:s.show_region_asset_shelf===true,
   tool:read(()=>C.workspace?.tools.from_space_node()?.idname),
   group:!!t&&bpy.data.node_groups.get(t.name)===t,
   groups:groups.map(g=>g.name),zones:t?read(()=>s.studio_zones(t)):null,wire_style:t?read(()=>s.studio_wire_styles(t)):null,
   nodes:nodes.map(n=>{{
     const name=n.name,type=n.bl_idname,label=n.label,group=n.node_tree,groupName=group?.name;
     const hide=n.hide,options=n.show_options,outputValue=type==='ShaderNodeValue'||type==='ShaderNodeRGB';
     return [name,title(n,type,name,label,groupName),type,vec(n.location_absolute??n.location),n.width,n.height,
        n.select,hide,n.mute,n.use_custom_color?vec(n.color):null,groupName,read(()=>panels(n,type,group)),
        inputs(n,type),n.outputs.values().map(p=>socket(p,outputValue,null)),
        timing?read(()=>n.execution_time):null,read(()=>n.warnings.map(w=>w.message)),read(()=>n.is_active_viewer),options,
        indexes.get(n.parent?.__h),n.label_size,preview&&n.show_preview,
        n.is_active_output,label,hide||!options?null:read(()=>drawOptions(n,type))];
   }}),
   links:wires}};
"#)));
static SET: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}
let owner=s;
if(params.node) {{
    const t=node_tree(); if(t?.name!==params.tree) throw Error('The active node tree changed');
    owner=t.nodes.get(params.node); if(!owner)throw Error('The node was removed');
    if(params.socket)owner=(params.output?owner.outputs:owner.inputs).values().find(p=>p.identifier===params.socket);
}}
const path=params.field.split('.'),field=path.pop();
for(const name of path)owner=owner?.[name];
if(!owner)throw Error('The property owner was removed');
owner[field]=params.image?(D.images.get(params.value)??null):params.value;
return ['FINISHED'];
"#)));
static ADD: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}{VIEW_POINT}
const t=node_tree();if(!t||t.name!==params.tree)throw Error('The active node tree changed');
const ctx={{node_tree:t}};
s.studio_view_bounds(params.bounds,params.size);
s.cursor_location=params.at;
const [x,y]=view(params.at);
ctx.event={{mouse_region_x:x,mouse_region_y:y}};
if(params.asset)ctx.asset=params.asset;
 const count=t.nodes.values().length;
 const status=op(params.op,params.args,ctx);
 if(!status.includes('FINISHED'))return [];
 const added=t.nodes.values().slice(count);
 if(added.length){{
     const [a,b]=vec(added[0].location_absolute??added[0].location);
     const dx=params.at[0]-a,dy=params.at[1]-b;
     for(const n of added)if(!added.some(p=>p.__h===n.parent?.__h)){{
         const [x,y]=vec(n.location);
         n.location=[x+dx,y+dy];
     }}
 }}
 return added.map(n=>n.name);
"#)));
static SAVE_VIEW: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}
if(node_tree()?.name===params.tree&&JSON.stringify(tree_path())===JSON.stringify(params.path))
    s.studio_view_bounds(params.bounds,params.size);
return null;
"#)));
static DRAG_SEARCH: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}
const t=node_tree();if(!t||t.name!==params.tree)throw Error('The active node tree changed');
const node=t.nodes.get(params.node);
const socket=(params.output?node?.outputs:node?.inputs)?.values().find(p=>p.identifier===params.socket);
if(!socket)throw Error('The source socket was removed');
const choices=t.studio_link_search(socket);
if(params.index==null)return {{serial:params.serial,choices}};
if(choices[params.index]!==params.label)throw Error('Link choices changed; search again');
s.cursor_location=params.at;
const count=t.nodes.values().length;
const status=op('node.link_search',{{link_operation_index:params.index}},{{node_tree:t,active_node:node,socket}});
return status.includes('FINISHED')?t.nodes.values().slice(count).map(n=>n.name):[];
"#)));
static PICK: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}{VIEW_POINT}
const t=node_tree();if(!t||t.name!==params.tree)throw Error('The active node tree changed');
const ctx={{node_tree:t}};
if(params.cancel) {{
    for(const name of params.cancel) {{
        const node=t.nodes.get(name);
        if(node)t.nodes.remove(node);
    }}
    return ['FINISHED'];
}}
if(params.id==='node.group_edit') {{
    ctx.active_node=t.nodes.get(params.node);if(!ctx.active_node)throw Error('The group was removed');
    return op(params.id,{{exit:false}},ctx);
}}
if(params.bounds)s.studio_view_bounds(params.bounds,params.size);
if(params.from) {{
    const [x,y]=view(params.from),[ex,ey]=view(params.to);
    ctx.event={{mouse_region_x:x,mouse_region_y:y,end_mouse_region_x:ex,end_mouse_region_y:ey,ctrl:!!params.no_insert}};
    if(params.select)op('node.select',{{location:[x,y],deselect_all:true}},ctx);
    const status=op(params.id,params.args,ctx);
    if(params.id==='node.translate_attach'&&status.includes('FINISHED')&&!params.no_insert)op('node.insert_offset',{{}},ctx);
    return status;
}}
if(params.box) {{
    const [x,y]=view(params.box[0]),[ex,ey]=view(params.box[1]);
    return op(params.id,{{...params.args,xmin:Math.floor(Math.min(x,ex)),xmax:Math.ceil(Math.max(x,ex)),
       ymin:Math.floor(Math.min(y,ey)),ymax:Math.ceil(Math.max(y,ey)),wait_for_input:false}},ctx);
}}
if(params.path) {{
    const path=params.path.map(p=>({{loc:view(p)}}));
    return op(params.id,{{...params.args,path}},ctx);
}}
if(params.id==='node.select_circle') {{
    const [x,y]=view(params.at);
    return op(params.id,{{...params.args,x:Math.floor(x),y:Math.floor(y),wait_for_input:false}},ctx);
}}
if(params.id==='node.select_link_viewer')
    return op(params.id,{{NODE_OT_select:{{location:view(params.at),deselect_all:true}},NODE_OT_link_viewer:{{}}}},ctx);
return op(params.id,{{...params.args,location:view(params.at)}},ctx);
"#)));
static LINK_PORTS:LazyLock<String>=LazyLock::new(||script(&format!(r#"{TREE}
const t=node_tree();if(!t||t.name!==params.tree)throw Error('The active node tree changed');
function port([name,id,output]) {{
    const n=t.nodes.get(name);
    return (output?n?.outputs:n?.inputs)?.values().find(p=>p.identifier===id);
}}
const socket=port(params.from);
if(!socket)throw Error('The socket was removed');
if(!params.to) {{
    const [name,id,output]=params.from;
    for(const link of t.links.values()) {{
        const [node,port]=output?[link.from_node,link.from_socket]:[link.to_node,link.to_socket];
        if(node.name===name&&port.identifier===id)t.links.remove(link);
    }}
    return ['FINISHED'];
}}
const target_socket=port(params.to);
if(!target_socket)throw Error('The destination socket was removed');
return op('node.link',{{detach:params.detach}},{{node_tree:t,socket,target_socket}});
"#)));
static NODE_PANEL:LazyLock<String>=LazyLock::new(||script(&format!(r#"{TREE}
const t=node_tree();if(!t||t.name!==params.tree)throw Error('The active node tree changed');
const n=t.nodes.get(params.node);if(!n)throw Error('The node was removed');
const panel=Array.from(n.panel_states).find(p=>p.identifier===params.panel);
if(panel)panel.is_collapsed=params.closed;
else n.studio_set_panel_state(params.panel,params.closed);
return ['FINISHED'];
"#)));
static PREVIEW:LazyLock<String>=LazyLock::new(||script(&format!(r#"{TREE}
const t=node_tree(),n=t?.name===params.tree?t.nodes.get(params.node):null;
try {{return {{serial:params.serial,image:n?.show_preview?s.studio_preview(n,128):null}};}}
catch(e) {{return {{serial:params.serial,error:String(e)}};}}
"#)));
static SWAP_LINKS: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{TREE}
const t=node_tree();if(!t||t.name!==params.tree) throw Error('The active node tree changed');
const links=t.links.values(), find=(key)=>links.find(l=>l.from_node.name===key[0]&&l.from_socket.identifier===key[1]&&
    l.to_node.name===key[2]&&l.to_socket.identifier===key[3]);
const from=find(params.from),to=find(params.to);
if(!from||!to||from.to_socket!==to.to_socket)throw Error('The multi-input link changed');
from.swap_multi_input_sort_id(to);
return ['FINISHED'];
"#)));

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Port { node: usize, output: bool, socket: usize }

#[derive(PartialEq)]
struct Socket {
    id: String,
    name: String,
    kind: String,
    hidden: bool,
    folded:bool,
    multi: bool,
    span:f32,
    default: Value,
    shape:SocketShape,
    factor:bool,
    value_label:Option<String>,
    components:usize,
    choices:Vec<(String,String)>,
    optional_label:bool,
    at: Pos2,
}

const SOCKET_ROW:f32=22.0;
const COMPONENT_ROW:f32=20.0;
const COMPONENT_GAP:f32=2.0;

fn socket_rows(components:usize)->f32 {
    SOCKET_ROW+components as f32*COMPONENT_ROW+if components>0{COMPONENT_GAP}else{0.0}
}

impl Socket {
    fn rows(&self)->f32{socket_rows(self.components)}
}

#[derive(PartialEq)]
struct Card {
    name: String,
    title: String,
    kind: String,
    label:String,
    bounds: Rect,
    selected: bool,
    output_active:bool,
    collapsed: bool,
    muted: bool,
    color: Option<Color32>,
    group: bool,
    parent:Option<usize>,
    frame_label_size:f32,
    preview:bool,
    input: Vec<Socket>,
    output: Vec<Socket>,
    time:Option<String>,
    warning_label:Option<String>,
    viewer: bool,
    options:Vec<NodeOption>,
    panels:Vec<NodePanel>,
}

#[derive(PartialEq)]
struct NodePanel {id:i64,title:String,closed:bool,depth:usize,y:f32}

#[derive(PartialEq)]
struct NodeOption {
    id:String, label:String,value:Value, choices:Vec<(String,String)>, image:bool,y:f32,unit:Option<OptionUnit>,
}

#[derive(PartialEq)]
enum OptionUnit { Angle, Distance }

impl NodeOption {
    fn display_value(&self)->String {
        let Some(value)=self.value.as_f64() else{return display(&self.value);};
        match self.unit {
            Some(OptionUnit::Angle)=>{
                let text=format!("{:.3}",value.to_degrees());
                format!("{}°",text.trim_end_matches('0').trim_end_matches('.'))
            }
            Some(OptionUnit::Distance)=>format!("{value} m"),
            None=>display(&self.value),
        }
    }
    fn caption(&self)->&str{
        self.value.as_str().and_then(|value|self.choices.iter().find(|(id,_)|id==value).map(|(_,name)|name.as_str()))
            .unwrap_or_else(||self.value.as_str().filter(|s|!s.is_empty()).unwrap_or(&self.label))
    }
}

impl Card {
    fn frame(&self) -> bool { self.kind == "NodeFrame" }
    fn reroute(&self) -> bool { self.kind == "NodeReroute" }
    fn sockets(&self, output: bool) -> &[Socket] { if output { &self.output } else { &self.input } }
}

#[derive(PartialEq)]
struct Link { from:Port,to:Port,muted:bool,invalid:bool,hidden:bool,order:i64,y:f32,flags:i64,field:bool,gizmo:bool }

/// Marks the links a gizmo writes back through: into a gizmo's value, and on
/// upstream through the nodes that can invert a value.
fn mark_gizmo_links(links:&mut [Link],cards:&[Card]) {
    let mut open=Vec::new();
    for link in links.iter_mut() {
        let card=&cards[link.to.node];
        if card.kind.starts_with("GeometryNodeGizmo")&&card.input[link.to.socket].id=="Value" {
            link.gizmo=true;
            open.push(link.from.node);
        }
    }
    while let Some(node)=open.pop() {
        let every_input=match cards[node].kind.as_str() {
            "NodeReroute"|"ShaderNodeCombineXYZ"=>true,
            "ShaderNodeMath"|"ShaderNodeVectorMath"|"ShaderNodeSeparateXYZ"|"ShaderNodeMapRange"=>false,
            _=>continue,
        };
        for link in links.iter_mut().filter(|l|!l.gizmo&&l.to.node==node&&(every_input||l.to.socket==0)) {
            link.gizmo=true;
            open.push(link.from.node);
        }
    }
}

#[derive(Default)]
struct Graph {
    name: String,
    kind: String,
    path: Vec<String>,
    show_path:bool,
    owner:[String;3],
    shader: String,
    subtype: String,
    engine: String,
    light: bool,
    is_group: bool,
    readonly: bool,
    overlays: bool,
    timing: bool,
    wire_colors:bool,
    curving:f32,
    dash_alpha:f32,
    backdrop: bool,
    groups: Vec<String>,
    active: Option<usize>,
    cards: Vec<Card>,
    card_epochs:Vec<u64>,
    next_card_epoch:u64,
    snapshot_epoch:u64,
    wire_epoch:u64,
    links: Vec<Link>,
    multi_links:HashMap<Port,Vec<usize>>,
    zones:Vec<zone::Zone>,
    outlines:Vec<zone::Outline>,
    card_index: Spatial,
    link_index: Spatial,
    zone_index: Spatial,
}


impl Graph {
    fn update(&mut self, data: &Value) {
        self.snapshot_epoch=self.snapshot_epoch.wrapping_add(1);
        let wire_style=(self.curving,self.dash_alpha,self.overlays,self.wire_colors);
        self.name = owned(&data["tree"]);
        self.kind = owned(&data["kind"]);
        self.shader = owned(&data["shader"]);
        self.subtype = owned(&data["subtype"]);
        self.engine = owned(&data["engine"]);
        self.light = flag(&data["light"]);
        self.readonly = flag(&data["readonly"]);
        self.is_group = flag(&data["group"]);
        self.overlays = data["overlays"].as_bool().unwrap_or(true);
        self.timing = flag(&data["timing"]);
        self.wire_colors=data["wires"].as_bool().unwrap_or(true);
        self.backdrop = flag(&data["backdrop"]);
        self.path = list(&data["path"]).map(|p|owned(&p[1])).collect();
        self.show_path=flag(&data["show_path"]);
        self.owner=std::array::from_fn(|i|owned(&data["owner"][i]));
        self.groups = list(&data["groups"]).map(owned).collect();
        let old_cards=std::mem::take(&mut self.cards);
        let old_epochs=std::mem::take(&mut self.card_epochs);
        self.cards.reserve(old_cards.len());
        for row in list(&data["nodes"]) {
            let origin = point(&row[3]).unwrap_or(Pos2::ZERO);
            let origin = pos2(origin.x.round(),origin.y.round());
            let kind = s(&row[2]);
            let collapsed = flag(&row[7]);
            let w = number(&row[4]).filter(|w| *w > 0.0).unwrap_or(140.0);
            let n_out = list(&row[13]).filter(|r| !flag(&r[3])).count();
            let n_in = list(&row[12]).filter(|r| !flag(&r[3])).count();
            let option_rows=list(&row[23]).enumerate().map(|(i,v)|NodeOption {
                id:owned(&v[0]),label:owned(&v[1]),value:v[2].clone(),
                choices:list(&v[3]).map(|v|(owned(&v[0]),owned(&v[1]))).collect(),
                image:flag(&v[4]),y:origin.y-36.0-(n_out+i) as f32*22.0,
                unit:match s(&v[5]){"ANGLE"=>Some(OptionUnit::Angle),"DISTANCE"=>Some(OptionUnit::Distance),_=>None},
            }).collect::<Vec<_>>();
            let n_options=option_rows.len();
            let input_gap=if n_options>0{4.0}else{0.0};
            let stacked=|value:&Value| if !flag(&value[7])&&matches!(s(&value[2]),"VECTOR"|"INT_VECTOR"|"ROTATION"){
                value[5].as_array().map_or(0,|v|v.len())
            } else {0};
            let aligned=kind=="GeometryNodeTransform"&&n_out>0&&n_in>0;
            let input_height=list(&row[12]).filter(|v|!flag(&v[3])).map(|v|socket_rows(stacked(v))).sum::<f32>();
            let h = if collapsed { n_out.max(n_in).max(2) as f32*10.0+8.0 } else if kind == "NodeFrame" {
                number(&row[5]).filter(|h| *h > 0.0).unwrap_or(100.0)
            } else { ((n_out+n_options-usize::from(aligned)) as f32*SOCKET_ROW+input_height+26.0+input_gap).max(40.0) };
            let bounds = if kind == "NodeReroute" { Rect::from_center_size(origin, Vec2::splat(10.0)) }
                else if collapsed {Rect::from_center_size(origin+vec2(w*0.5,-10.),vec2(w,h))}
                else { Rect::from_min_max(pos2(origin.x, origin.y-h), pos2(origin.x+w, origin.y)) };
            let sockets = |data: &Value, output, count: usize, offset: usize| {
                let mut line=0;
                let mut y=origin.y-34.0-offset as f32*22.0-if output{0.0}else{input_gap};
                list(data).map(|row| {
                    let hidden = flag(&row[3]);
                    let components=if output||collapsed{0}else{stacked(row)};
                    let at = if kind == "NodeReroute" { origin }
                        else if collapsed { pos2(if output { bounds.right() } else { bounds.left() }, bounds.center().y + ((count as f32-1.0)*0.5-line as f32)*10.0) }
                        else { pos2(if output { bounds.right() } else { bounds.left() },y) };
                    if !hidden {line+=1;y-=socket_rows(components);}
                    Socket {id:owned(&row[0]),name:owned(&row[1]),kind:owned(&row[2]),hidden,folded:false,multi:flag(&row[4]),span:0.,
                        value_label:(!row[5].is_null()&&components==0).then(||display(&row[5])),default:row[5].clone(),
                        shape:SocketShape::read(s(&row[6])),factor:flag(&row[8]),components,at,
                        choices:list(&row[9]).map(|v|(owned(&v[0]),owned(&v[1]))).collect(),optional_label:flag(&row[10])}
                }).collect()
            };
            let warnings=list(&row[15]).map(owned).collect::<Vec<_>>();
            let mut card=Card {name:owned(&row[0]),title:owned(&row[1]),kind:kind.to_owned(),label:owned(&row[22]),bounds,
                selected:flag(&row[6]),output_active:flag(&row[21]),collapsed,muted:flag(&row[8]),color:rgb(&row[9]),group:row[10].is_string(),
                input:sockets(&row[12],false,n_in,n_out+n_options-usize::from(aligned)),output:sockets(&row[13],true,n_out,0),
                time:row[14].as_f64().map(|s|format!("{:.2} ms",s*1000.)),
                warning_label:(!warnings.is_empty()).then(||format!("{} Warning{}",warnings.len(),if warnings.len()==1{""}else{"s"})),
                viewer:flag(&row[16]),options:option_rows,
                parent:row[18].as_u64().map(|p|p as usize),frame_label_size:number(&row[19]).unwrap_or(20.),preview:flag(&row[20]),panels:Vec::new()};
            if !collapsed&&!row[11].is_null() {place_panels(&mut card,&row[11],origin,n_out);}
            self.cards.push(card);
        }
        self.active = data["active"].as_u64().map(|v| v as usize).filter(|&v| v < self.cards.len());
        let old_links=std::mem::take(&mut self.links);
        self.links.reserve(old_links.len());
        self.multi_links.clear();
        {
            let cards = &self.cards;
            let port = |node: &Value, id: &Value, output| {
                let node = usize::try_from(node.as_u64()?).ok()?;
                let socket = cards.get(node)?.sockets(output).iter().position(|row| row.id == s(id))?;
                Some(Port { node, output, socket })
            };
            self.curving=number(&data["wire_style"]["curving"]).unwrap_or(4.);
            self.dash_alpha=number(&data["wire_style"]["dash"]).unwrap_or(0.5);
            for (row_index,row) in list(&data["links"]).enumerate() {
                let wire=&data["wire_style"]["links"][row_index];
                if let (Some(from), Some(to)) = (port(&row[0], &row[1], true), port(&row[2], &row[3], false)) {
                    let i=self.links.len();
                    self.links.push(Link {from,to,muted:flag(&row[4]),invalid:flag(&row[5]),hidden:flag(&row[7]),
                        order:row[6].as_i64().unwrap_or(0),y:0.,flags:wire[0].as_i64().unwrap_or(0),field:flag(&wire[1]),gizmo:false});
                    if !self.links[i].hidden&&cards[to.node].input[to.socket].multi {
                        self.multi_links.entry(to).or_default().push(i);
                    }
                }
            }
        }
        mark_gizmo_links(&mut self.links,&self.cards);
        for (port,links) in &mut self.multi_links {
            links.sort_unstable_by_key(|&i|std::cmp::Reverse(self.links[i].order));
            let half=(links.len().saturating_sub(1) as f32)*0.5;
            let step=if self.cards[port.node].collapsed{0.}else{5.};
            for (row,&i) in links.iter().enumerate() {self.links[i].y=(half-row as f32)*step;}
            self.cards[port.node].input[port.socket].span=half*step;
        }
        if old_links!=self.links||wire_style!=(self.curving,self.dash_alpha,self.overlays,self.wire_colors)
            ||self.links.iter().flat_map(|l|[l.from,l.to]).any(|p|{
                let Some(before)=old_cards.get(p.node)else{return true;};
                let after=&self.cards[p.node];
                let Some(socket)=before.sockets(p.output).get(p.socket)else{return true;};
                let new=self.socket(p);
                before.selected!=after.selected||before.reroute()!=after.reroute()
                    ||socket.at!=new.at||socket.hidden!=new.hidden||socket.kind!=new.kind
            }) {
            self.wire_epoch=self.wire_epoch.wrapping_add(1);
        }
        let old=old_cards.iter().zip(old_epochs).map(|(card,epoch)|(card.name.as_str(),(card,epoch))).collect::<HashMap<_,_>>();
        self.card_epochs.extend(self.cards.iter().map(|card|{
            if let Some((_,epoch))=old.get(card.name.as_str()).filter(|(before,_)|*before==card) {
                *epoch
            } else {
                self.next_card_epoch=self.next_card_epoch.wrapping_add(1);
                self.next_card_epoch
            }
        }));
        self.card_index.rebuild(self.cards.iter().map(|n| {
            let mut bounds=n.bounds.expand(12.0);
            if n.preview&&!n.collapsed {bounds.max.y+=n.bounds.width();}
            bounds
        }));
        let cards = &self.cards;
        self.link_index.rebuild(self.links.iter().map(|l| {
            let pt = |p: Port| cards[p.node].sockets(p.output)[p.socket].at;
            wire_points(pt(l.from),pt(l.to)+vec2(0.,l.y),self.curving).into_iter()
                .fold(Rect::NOTHING,|r,p|r.union(Rect::from_min_max(p,p))).expand(5.)
        }));
        self.zones=zone::Zone::read(&data["zones"]);
        self.outlines=zone::outlines(&self.zones,&self.cards,|_|Vec2::ZERO,None);
        self.zone_index.rebuild(self.outlines.iter().map(zone::Outline::bounds));
    }

    fn socket(&self, p: Port) -> &Socket { &self.cards[p.node].sockets(p.output)[p.socket] }
    fn shifts(&self, i: usize, source: Option<usize>) -> bool {
        let Some(source)=source else{return false;};
        let selected=self.cards[source].selected;
        let mut at=Some(i);
        for _ in 0..self.cards.len() {
            let Some(i)=at else{break;};
            let Some(card)=self.cards.get(i) else{break;};
            if i==source||selected&&card.selected {return true;}
            at=card.parent;
        }
        false
    }
    fn link_key(&self,index:usize)->[&str;4] {
        let l=&self.links[index];
        [&self.cards[l.from.node].name,&self.socket(l.from).id,&self.cards[l.to.node].name,&self.socket(l.to).id]
    }
    fn multi_hit(&self,port:Port,at:Pos2)->Option<usize> {
        let socket=self.socket(port);
        self.multi_links.get(&port)?.iter().copied().min_by(|&a,&b|
            (at.y-socket.at.y-self.links[a].y).abs().total_cmp(&(at.y-socket.at.y-self.links[b].y).abs()))
    }
    fn hit_card(&self, p: Pos2) -> Option<usize> {
        let mut best = None;
        self.card_index.visit(Rect::from_min_max(p,p), |i| {
            let n = &self.cards[i];
            let inside = n.bounds.contains(p) && (!n.frame() || {
                let mut inside = n.bounds.shrink(5.0); inside.max.y -= 20.0; !inside.contains(p)
            });
            let priority = |i: usize| (!self.cards[i].frame(), Some(i) == self.active, self.cards[i].selected, i);
            if inside && best.is_none_or(|old| priority(i) > priority(old)) { best = Some(i); }
        });
        best
    }
    fn hit_port(&self, p: Pos2, radius: f32, output: Option<bool>) -> Option<Port> {
        let mut best = None;
        self.card_index.visit(Rect::from_center_size(p, Vec2::splat(radius*2.0)), |i| {
            let card = &self.cards[i];
            if card.frame() { return; }
            for side in [true, false] {
                if output.is_some_and(|expected| expected != side) { continue; }
                if card.reroute() && output.is_none() && side != (p.x >= card.bounds.center().x) { continue; }
                for (socket, item) in card.sockets(side).iter().enumerate().filter(|(_, p)| !p.hidden&&!p.folded) {
                    let distance=(p.x-item.at.x).powi(2)+((p.y-item.at.y).abs()-item.span).max(0.).powi(2);
                    if distance <= radius*radius && best.is_none_or(|(d, _)| distance < d) { best = Some((distance, Port { node:i,output:side,socket })); }
                }
            }
        });
        best.map(|(_, p)| p)
    }
}

#[derive(Clone, Copy)]
enum Gesture { Move(usize), Link {start:Port,detached:bool}, Swap(usize), Box, Path(&'static str), Circle }
struct Drag {
    from:Pos2, to:Pos2, kind:Gesture, button:PointerButton,
    mode:&'static str, path:Vec<Pos2>,
}
struct OffsetAnimation { from:HashMap<usize,Vec2>,extent:Vec2,started:f64 }
struct Placement {
    anchor:Pos2,
    at:Pos2,
    label:String,
    report:usize,
    nodes:Option<Vec<String>>,
    finish:Option<bool>,
}
struct Search { at: Pos2, source: Option<LinkSearch>, term: String, cursor: usize, focus: bool }
struct LinkSearch {
    node: String, socket: String, output: bool, serial: u64,
    choices: Option<Result<Vec<String>,String>>,
}
#[derive(Clone,Copy)]
enum InlineTarget { Socket {index:usize,output:bool}, Option(usize) }
struct Inline { node:usize, target:InlineTarget, value:Value }


pub struct Node {
    space: Space,
    view: View,
    view_path: Value,
    restore_view: Option<Rect>,
    view_changed_at: Option<f64>,
    viewport:Vec2,
    labels: LabelCache,
    retained:retained::Cards,
    retained_wires:retained::Wires,
    previews:PreviewCache,
    pending_offset:Option<(usize,Vec2)>,
    animation:Option<OffsetAnimation>,
    graph: Graph,
    snapshot: Option<u64>,
    error: Option<String>,
    sidebar: bool,
    sidebar_category:String,
    toolbar:bool,
    tool:String,
    shelf:bool,
    shelf_filter:String,
    shelf_category:&'static str,
    inventory:Inventory,
    thumbnails:Thumbnails,
    fit: Option<bool>,
    last_mouse: Option<Pos2>,
    drag: Option<Drag>,
    press_modifiers:egui::Modifiers,
    add_menu: Option<Pos2>,
    placement:Option<Placement>,
    search: Option<Search>,
    search_serial: u64,
    inline: Option<Inline>,
    visible: Vec<usize>,
    visible_zones:Vec<usize>,
    backdrop:Pixels,
    python_draw:crate::python_draw::Sample,
}

impl Node {
    pub fn new(space: Space) -> Self {
        Self { space, view:View::default(),view_path:Value::Null,restore_view:None,view_changed_at:None,viewport:Vec2::ZERO,labels:Default::default(),
            retained:Default::default(),retained_wires:Default::default(),previews:Default::default(),pending_offset:None,animation:None,
            graph:Graph::default(),snapshot:None,error:None,sidebar:false,sidebar_category:String::new(),
            toolbar:false,tool:String::new(),shelf:false,shelf_filter:String::new(),shelf_category:"",
            inventory:Default::default(),thumbnails:Default::default(),fit:None,last_mouse:None,drag:None,press_modifiers:Default::default(),
            add_menu:None,placement:None,search:None,search_serial:0,
            inline:None,visible:Vec::new(),visible_zones:Vec::new(),
            backdrop:Default::default(),
            python_draw:Default::default() }
    }

    fn sync(&mut self, ui:&Ui,cx: &mut Cx<'_>) {
        let key = format!("studio-nodes:{}", cx.area);
        match cx.client.query_serial(&key, &READ, json!({"area":cx.area})) {
            Some((serial,Ok(data))) if Some(serial) != self.snapshot => {
                let changed = self.graph.name != s(&data["tree"]) || self.graph.kind!=s(&data["kind"]) || self.view_path!=data["path"];
                self.snapshot=Some(serial);
                self.previews.clear();
                if let Some((source,delta))=self.pending_offset.take().filter(|_|!changed) {
                    self.animation=insert_animation(&self.graph,data,source,delta,ui.input(|i|i.time));
                } else {self.animation=None;}
                self.graph.update(data);
                self.sidebar=flag(&data["sidebar"]);
                self.toolbar=flag(&data["toolbar"]);
                self.tool=data["tool"].as_str().unwrap_or("builtin.select_box").to_owned();
                self.shelf=flag(&data["shelf"]);
                self.error = None;
                self.inline = None;
                if changed {
                    self.view_path=data["path"].clone();
                    self.restore_view=view_bounds(&data["view"]);
                    self.fit=None;
                    self.view_changed_at=None;
                    self.drag=None;
                    self.search=None;
                    self.add_menu=None;
                    self.placement=None;
                }
            }
            Some((_,Err(err))) => self.error = Some(err.clone()),
            _ => {}
        }
    }

    fn add_args(action:Add<'_>)->Option<(&'static str,Value,Value)> {
        let (id, args) = match action {
            Add::Entry(e) if e.id.starts_with("node.") => (e.id, Value::Object(
                e.settings.split('\t').filter_map(|item|item.split_once('='))
                    .map(|(k,v)|(k.to_owned(),json!(v))).collect())),
            Add::Entry(e) => {
                let settings: Vec<Value> = e.settings.split('\t').filter_map(|p| p.split_once('=')).map(|(k,v)|json!({"name":k,"value":v})).collect();
                ("node.add_node", json!({"type":e.id,"settings":settings,"visible_output":e.output}))
            }
            Add::Group(name) => ("node.add_group", json!({"name":name})),
            Add::Asset(asset) => ("node.add_group_asset",asset.args()),
            Add::Link(..) => return None,
        };
        Some((id,args,match action {Add::Asset(asset)=>asset.context(),_=>Value::Null}))
    }

    fn add(&self,cx:&mut Cx<'_>,action:Add<'_>,at:Pos2){
        if !self.graph.readonly&&let Some((id,args,asset))=Self::add_args(action){
            let root=self.asset_root(action);
            cx.client.submit(id,&ADD,self.add_params(cx.area,id,args,at,asset),root);
        }
    }

    fn add_params(&self,area:usize,id:&str,args:Value,at:Pos2,asset:Value)->Value{
        json!({"area":area,"tree":self.graph.name,"at":xy(at),"op":id,"args":args,"asset":asset,
            "bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y]})
    }

    fn asset_root(&self,action:Add<'_>)->Option<PathBuf>{
        match action {
            Add::Asset(asset)=>self.inventory.root(asset),
            Add::Entry(entry) if entry.settings.split('\t').any(|setting|setting=="asset_library_type=ESSENTIALS")=>
                crate::editors::files::essentials_root().map(std::path::Path::to_owned),
            _=>None,
        }
    }

    fn place(&mut self,cx:&mut Cx<'_>,code:&str,params:Value,anchor:Pos2,root:Option<PathBuf>){
        let label=format!("Place node: {}",cx.area);
        let report=cx.client.reports.len();
        cx.client.submit(&label,code,params,root);
        self.placement=Some(Placement{anchor,at:anchor,label,report,nodes:None,finish:None});
    }

    fn update_placement(&mut self,ui:&Ui,cx:&mut Cx<'_>,canvas:&Canvas,blocked:&[Rect])->bool {
        let Some(mut placement)=self.placement.take() else{return false;};
        if placement.nodes.is_none(){
            let reports=&cx.client.reports;
            if let Some((_,answer))=reports[placement.report.min(reports.len())..].iter().find(|(label,_)|label==&placement.label) {
                match answer {
                    Ok(data) if data.as_array().is_some_and(|v|!v.is_empty())=>
                        placement.nodes=Some(list(data).map(owned).collect()),
                    Ok(_)=>return true,
                    Err(error)=>{self.error=Some(error.clone());return true;}
                }
            }
            placement.report=reports.len();
        }
        let r=&canvas.response;
        let pointer=ui.input(|i|i.pointer.hover_pos());
        let free=pointer.is_some_and(|p|r.rect.contains(p)&&!blocked.iter().any(|r|r.contains(p)));
        if placement.finish.is_none(){
            if let Some(p)=pointer {placement.at=canvas.world(p);}
            if r.secondary_clicked()||ui.input(|i|i.key_pressed(Key::Escape)){placement.finish=Some(false);}
            else if (free&&r.clicked())||ui.input(|i|i.key_pressed(Key::Enter)){placement.finish=Some(true);}
        }
        if let (Some(confirm),Some(nodes))=(placement.finish,placement.nodes.as_ref()) {
            if !confirm {
                cx.client.edit("Cancel node placement",&PICK,json!({"area":cx.area,"tree":self.graph.name,"cancel":nodes}));
                return true;
            }
            if let Some(source)=self.graph.cards.iter().position(|n|nodes.contains(&n.name)) {
                let delta=placement.at-placement.anchor;
                let no_insert=ui.input(|i|i.modifiers.ctrl);
                if !no_insert{self.pending_offset=Some((source,delta));}
                cx.client.edit("node.translate_attach",&PICK,json!({
                    "area":cx.area,"tree":self.graph.name,"id":"node.translate_attach",
                    "from":xy(placement.anchor),"to":xy(placement.at),"no_insert":no_insert,
                    "bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y],
                    "args":{"TRANSFORM_OT_translate":{"value":[delta.x,delta.y,0.0]}}}));
                return true;
            }
        }
        self.placement=Some(placement);
        true
    }

    fn start_link_search(&mut self, cx:&mut Cx<'_>, at:Pos2, port:Port) {
        self.search_serial=self.search_serial.wrapping_add(1);
        let source=LinkSearch {
            node:self.graph.cards[port.node].name.clone(),socket:self.graph.socket(port).id.clone(),
            output:port.output,serial:self.search_serial,choices:None,
        };
        cx.client.invalidate(&format!("studio-node-link-search:{}",cx.area));
        self.search=Some(Search::new(at,Some(source)));
    }

    fn pick(&self, cx: &mut Cx<'_>, p: Pos2, toggle: bool) {
        cx.client.edit("node.select", &PICK, json!({"area":cx.area,"tree":self.graph.name,"id":"node.select","at":xy(p),
            "bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y],"args":{"deselect_all":true,"toggle":toggle}}));
    }

    fn circle_select(&self,cx:&mut Cx<'_>,at:Pos2,mode:&str){
        cx.client.edit("node.select_circle",&PICK,json!({"area":cx.area,"tree":self.graph.name,
            "id":"node.select_circle","at":xy(at),"bounds":self.bounds(),
            "size":[self.viewport.x,self.viewport.y],"args":{"mode":mode,"radius":25}}));
    }

    fn op(&self, cx: &mut Cx<'_>, id: &str, args: Value) {
        cx.client.op(id, args, cx.area);
    }

    fn bounds(&self)->[f32;4] {
        let size=self.viewport/self.view.zoom*0.5;
        let p=self.view.center;
        [p.x-size.x,p.x+size.x,p.y-size.y,p.y+size.y]
    }

    fn context(&mut self, ui: &mut Ui, cx: &mut Cx<'_>, canvas: &Canvas, blocked:&[Rect]) {
        let r = &canvas.response;
        let free=|p|!blocked.iter().any(|rect|rect.contains(p));
        let pos = r.interact_pointer_pos().or_else(|| ui.input(|i| i.pointer.hover_pos()));
        let hover=r.hovered()&&pos.is_some_and(free);
        if hover && let Some(p) = pos { self.last_mouse = Some(canvas.world(p)); }
        let at = self.last_mouse.unwrap_or(self.view.center);
        if self.search.is_none() && self.inline.is_none() && hover && !ui.ctx().egui_wants_keyboard_input() {
            let (search, all, del, frame, frame_sel) = ui.input(|i| (
                i.key_pressed(Key::F3),
                !i.modifiers.shift && i.key_pressed(Key::A), i.key_pressed(Key::Delete), i.key_pressed(Key::Home),
                i.key_pressed(Key::Period)));
            if search && !self.graph.readonly { self.search = Some(Search::new(at,None)); }
            if all { self.op(cx,"node.select_all",json!({"action":"SELECT"})); }
            if del && !self.graph.readonly { self.op(cx,"node.delete",json!({})); }
            if frame { self.fit=Some(false); }
            if frame_sel { self.fit=Some(true); }
            if matches!(self.graph.kind.as_str(),"CompositorNodeTree"|"GeometryNodeTree") {
                const DIGITS:[Key;9]=[Key::Num1,Key::Num2,Key::Num3,Key::Num4,Key::Num5,Key::Num6,Key::Num7,Key::Num8,Key::Num9];
                if let Some((index,set))=ui.input(|i|DIGITS.iter().position(|&k|i.key_pressed(k)).map(|n|(n+1,i.modifiers.ctrl))) {
                    self.op(cx,if set{"node.viewer_shortcut_set"}else{"node.viewer_shortcut_get"},json!({"viewer_index":index}));
                }
            }
        }
        if self.add_menu.is_some()||self.search.is_some()||self.inline.is_some(){return;}
        if ui.input(|i| i.key_pressed(Key::Escape)) { self.drag = None;return; }
        let mods=ui.input(|i|i.modifiers);
        if ui.input(|i|i.pointer.any_pressed()) {self.press_modifiers=mods;}
        let (shift,ctrl)=(mods.shift,mods.ctrl);
        let primary=r.drag_started_by(PointerButton::Primary);
        let secondary=r.drag_started_by(PointerButton::Secondary);
        if (primary||secondary) && let Some(p)=pos
            && let Some(start)=ui.input(|i|i.pointer.press_origin()).or(pos).filter(|&p|free(p))
        {
            let from=canvas.world(start);
            let egui::Modifiers{shift,ctrl,alt,..}=self.press_modifiers;
            let mode=if ctrl&&(!alt||shift) {"SUB"}else if shift||ctrl&&alt {"ADD"}else{"SET"};
            let path=if self.graph.readonly { None }else if secondary {
                match (shift,ctrl,alt) {
                    (true,false,false)=>Some("node.add_reroute"),
                    (false,true,false)=>Some("node.links_cut"),
                    (false,true,true)=>Some("node.links_mute"),
                    _=>None,
                }
            } else {
                match self.tool.as_str(){
                    "builtin.links_cut"=>Some("node.links_cut"),
                    "builtin.links_mute"=>Some("node.links_mute"),
                    "builtin.add_reroute"=>Some("node.add_reroute"),
                    _=>None,
                }
            };
            let kind=if let Some(op)=path {Some(Gesture::Path(op))}
                else if primary && matches!(self.tool.as_str(),"builtin.select"|"builtin.select_box"|"builtin.select_circle"|"builtin.select_lasso") {
                    Some(if !self.graph.readonly&&let Some(port)=self.graph.hit_port(from,10.0/canvas.view.zoom,None) {
                        if shift&&let Some(index)=self.graph.multi_hit(port,from) {Gesture::Swap(index)}
                        else {
                            let detached=if port.output {ctrl&&self.graph.links.iter().any(|l|l.from==port&&!l.hidden)}
                                else {!self.graph.socket(port).multi&&self.graph.links.iter().any(|l|l.to==port&&!l.hidden)};
                            Gesture::Link {start:port,detached}
                        }
                    } else if !self.graph.readonly&&let Some(node)=self.graph.hit_card(from) {Gesture::Move(node)}
                    else { match self.tool.as_str() {
                        "builtin.select_circle"=>Gesture::Circle,
                        "builtin.select_lasso"=>Gesture::Path("node.select_lasso"),
                        _ if ctrl&&alt=>Gesture::Path("node.select_lasso"),
                        _=>Gesture::Box,
                    }})
                } else {None};
            if let Some(kind)=kind {
                let path=if matches!(kind,Gesture::Path(_)|Gesture::Circle){vec![from]}else{Vec::new()};
                let button=if primary{PointerButton::Primary}else{PointerButton::Secondary};
                self.drag=Some(Drag {from,to:canvas.world(p),kind,button,mode,path});
            }
        }
        if let (Some(d),Some(p))=(&mut self.drag,pos) {
            d.to=canvas.world(p);
            if d.path.last().is_some_and(|last|last.distance_sq(d.to)*canvas.view.zoom.powi(2)>=1.0) {d.path.push(d.to);}
        }
        if self.drag.as_ref().is_some_and(|d|r.drag_stopped_by(d.button)) && let Some(d)=self.drag.take(){
            match d.kind {
                Gesture::Move(n) => {
                    let delta=d.to-d.from;
                    let no_insert=ui.input(|i|i.modifiers.ctrl);
                    if !no_insert {self.pending_offset=Some((n,delta));}
                    cx.client.edit("node.translate_attach", &PICK,json!({"area":cx.area,"tree":self.graph.name,"id":"node.translate_attach",
                        "from":xy(d.from),"to":xy(d.to),"select":!self.graph.cards[n].selected,"no_insert":no_insert,
                        "bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y],
                        "args":{"TRANSFORM_OT_translate":{"value":[delta.x,delta.y,0.0]}}}));
                }
                Gesture::Link {start,detached} => {
                    let endpoint=|p:Port|json!([self.graph.cards[p.node].name,self.graph.socket(p).id,p.output]);
                    let direction=Some(if detached{start.output}else{!start.output});
                    let drop=canvas.screen(d.to);
                    if r.rect.contains(drop)&&free(drop) {
                        if let Some(target)=self.graph.hit_port(d.to,10.0/canvas.view.zoom,direction) {
                            if target!=start&&target.node!=start.node {
                                cx.client.edit("node.link",&LINK_PORTS,json!({"area":cx.area,"tree":self.graph.name,
                                    "from":endpoint(start),"to":endpoint(target),"detach":detached}));
                            }
                        } else if detached {
                            cx.client.edit("node.link",&LINK_PORTS,json!({"area":cx.area,"tree":self.graph.name,"from":endpoint(start)}));
                        } else if !matches!(self.graph.socket(start).kind.as_str(),"CUSTOM"|"TEXTURE") {
                            self.start_link_search(cx,d.to,start);
                        }
                    }
                }
                Gesture::Swap(index) => {
                    let port=self.graph.links[index].to;
                    if self.graph.hit_port(d.to,10.0/canvas.view.zoom,Some(false))==Some(port) &&
                        let Some(target)=self.graph.multi_hit(port,d.to).filter(|&i|i!=index) {
                        cx.client.edit("Reorder multi-input links",&SWAP_LINKS,json!({"area":cx.area,"tree":self.graph.name,
                            "from":self.graph.link_key(index),"to":self.graph.link_key(target)}));
                    }
                }
                Gesture::Box => {
                    cx.client.edit("node.select_box",&PICK,json!({"area":cx.area,"tree":self.graph.name,"id":"node.select_box",
                        "box":[xy(d.from),xy(d.to)],"bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y],
                        "args":{"mode":d.mode}}));
                }
                Gesture::Path(id)=>{
                    let args=if id=="node.select_lasso" {json!({"mode":d.mode})} else {json!({})};
                    cx.client.edit(id,&PICK,json!({"area":cx.area,"tree":self.graph.name,"id":id,
                        "path":d.path.into_iter().map(xy).collect::<Vec<_>>(),"bounds":self.bounds(),
                        "size":[self.viewport.x,self.viewport.y],"args":args}));
                }
                Gesture::Circle=>self.circle_select(cx,d.to,d.mode),
            }
        }
        if r.double_clicked() && hover && let Some(i) = self.graph.hit_card(at) {
            let n = &self.graph.cards[i];
            if n.group {
                cx.client.edit("node.group_edit",&PICK,json!({"area":cx.area,"tree":self.graph.name,"id":"node.group_edit","node":n.name}));
            }
        } else if r.clicked() && hover && matches!(self.tool.as_str(),"builtin.select"|"builtin.select_box"|"builtin.select_circle"|"builtin.select_lasso") {
            let mut edited=false;
            if shift&&ui.input(|i|i.modifiers.ctrl)&&matches!(self.graph.kind.as_str(),"GeometryNodeTree"|"CompositorNodeTree") {
                cx.client.edit("node.select_link_viewer",&PICK,json!({"area":cx.area,"tree":self.graph.name,"id":"node.select_link_viewer","at":xy(at),
                    "bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y]}));
                return;
            }
            if let Some(i) = self.graph.hit_card(at) {
                let n = &self.graph.cards[i];
                let header_y=if n.collapsed{n.bounds.center().y}else{n.bounds.max.y-10.0};
                if !self.graph.readonly&&!n.frame()&&!n.reroute()
                    && (header_y-at.y).abs()<=10.0&&at.x<n.bounds.left()+21.0
                {
                    cx.client.edit("Collapse Node",&SET,json!({"area":cx.area,"tree":self.graph.name,"node":n.name,
                        "field":"hide","value":!n.collapsed}));
                    return;
                }
                if !self.graph.readonly && let Some(panel)=n.panels.iter().find(|p|(p.y-at.y).abs()<9.) {
                    cx.client.edit("Node panel",&NODE_PANEL,json!({"area":cx.area,"tree":self.graph.name,"node":n.name,
                        "panel":panel.id,"closed":!panel.closed}));
                    return;
                }
                if !self.graph.readonly&&!n.collapsed&&at.x>=n.bounds.left()+10.0
                    && let Some((index,option))=n.options.iter().enumerate().find(|(_,option)|(option.y-at.y).abs()<9.0)
                {
                    if let Some(checked)=option.value.as_bool(){
                        cx.client.edit("Node option",&SET,json!({"area":cx.area,"tree":self.graph.name,"node":n.name,
                            "field":option.id,"value":!checked}));
                    } else {
                        self.inline=Some(Inline{node:i,target:InlineTarget::Option(index),value:option.value.clone()});
                    }
                    return;
                }
                if !self.graph.readonly && !n.collapsed && !n.reroute() && !n.frame()
                    && let Some((output,socket,p)) = [false,true].into_iter()
                        .flat_map(|output|n.sockets(output).iter().enumerate().map(move |(i,p)|(output,i,p)))
                        .find(|&(_,_,p)| !p.hidden&&!p.folded && !p.default.is_null()
                            && at.x>=if p.kind=="RGBA"&&!n.input.is_empty(){n.bounds.center().x}else{n.bounds.left()+10.0}
                            && at.y<=p.at.y+10.0&&at.y>=p.at.y-10.0-p.components as f32*COMPONENT_ROW) {
                    if let Some(checked)=p.default.as_bool(){
                        cx.client.edit("Node socket value",&SET,json!({"area":cx.area,"tree":self.graph.name,"node":n.name,
                            "socket":p.id,"output":output,"field":"default_value","value":!checked}));
                    } else {
                        self.inline = Some(Inline {node:i,target:InlineTarget::Socket{index:socket,output},value:p.default.clone()});
                    }
                    edited = true;
                }
            }
            if !edited {
                if self.tool=="builtin.select_circle"{self.circle_select(cx,at,if ctrl{"SUB"}else if shift{"ADD"}else{"SET"});}
                else {self.pick(cx,at,shift);}
            }
        }
        if !self.graph.readonly&&pos.is_none_or(free) { r.context_menu(|ui| crate::timeline::entries(ui,cx,"NODE_MT_context_menu")); }
    }

    fn surface(&mut self, ui: &mut Ui, cx: &mut Cx<'_>, blocked:&[Rect]) {
        let viewport=ui.available_rect_before_wrap();
        if let Some(bounds)=self.restore_view.take() {
            self.view=node_view(bounds,viewport.size());
        } else if self.viewport==Vec2::ZERO {
            self.view=node_view(Rect::from_min_max(pos2(-256.0,-256.0),pos2(768.0,768.0)),viewport.size());
        }
        self.viewport=viewport.size();
        let before=self.view;
        let fitted=self.fit.take().is_some_and(|selected|{
            let bounds=self.graph.cards.iter().filter(|n|!selected||n.selected)
                .fold(Rect::NOTHING,|r,n|r.union(n.bounds));
            let Some(view)=frame_nodes(bounds,viewport.size()) else{return false;};
            self.view=view;
            true
        });
        let canvas = self.view.show(ui,blocked,[0.05,2.31],true,|i|(i.smooth_scroll_delta.y*0.003).exp());
        let time=ui.input(|i|i.time);
        if self.view.center!=before.center || self.view.zoom!=before.zoom {self.view_changed_at=Some(time);}
        if let Some(changed)=self.view_changed_at {
            let r=&canvas.response;
            if fitted || r.drag_stopped_by(PointerButton::Middle) || !r.dragged_by(PointerButton::Middle)&&time-changed>=0.16 {
                self.view_changed_at=None;
                if !self.graph.name.is_empty() {
                    cx.client.edit("Node view",&SAVE_VIEW,json!({"area":cx.area,"tree":self.graph.name,"path":self.view_path,
                        "bounds":self.bounds(),"size":[self.viewport.x,self.viewport.y]}));
                }
            } else if !r.dragged_by(PointerButton::Middle) {
                ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((0.16-time+changed).max(0.001)));
            }
        }
        self.labels.begin(ui);
        let visuals=ui.visuals();
        canvas.background(Color32::from_gray(26));
        if !self.graph.name.is_empty() { canvas.dots(20.0,3,Color32::from_gray(48),ui.pixels_per_point()); }
        if self.graph.backdrop&&self.graph.kind=="CompositorNodeTree" {
            self.backdrop.draw_backdrop(ui,cx,&canvas);
        }
        if self.graph.name.is_empty() {
            if let Some(message)=self.error.as_deref().or_else(||self.snapshot.is_none().then_some("Loading node tree…")) {
                canvas.painter.text(canvas.response.rect.center(),Align2::CENTER_CENTER,message,
                    FontId::proportional(14.0),visuals.weak_text_color());
            }
            return;
        }
        if !self.update_placement(ui,cx,&canvas,blocked) {self.context(ui,cx,&canvas,blocked);}
        let visuals=ui.visuals();
        let graph=&self.graph;
        let placement=self.placement.as_ref().and_then(|p|Some((p.nodes.as_deref()?,p.at-p.anchor)));
        let (source,movement)=self.drag.as_ref().and_then(|d|match d.kind{
            Gesture::Move(n)=>Some((Some(n),d.to-d.from)),_=>None
        }).unwrap_or((None,placement.map_or(Vec2::ZERO,|(_,d)|d)));
        let decay=self.animation.as_ref().map_or(0.,|a|(1.-(time-a.started)/0.25).clamp(0.,1.) as f32).powi(3);
        if decay>0. {ui.ctx().request_repaint();} else {self.animation=None;}
        let offset=|i:usize| {
            let insert=self.animation.as_ref().and_then(|a|a.from.get(&i)).map_or(Vec2::ZERO,|delta|*delta*decay);
            let shifting=graph.shifts(i,source)||placement.is_some_and(|(nodes,_)|nodes.contains(&graph.cards[i].name));
            insert+if shifting {movement}else{Vec2::ZERO}
        };
        let viewport_world=canvas.visible();
        let visible=viewport_world.expand(12.0/canvas.view.zoom);
        let candidates=visible.union(visible.translate(-movement))
            .expand2(self.animation.as_ref().map_or(Vec2::ZERO,|a|a.extent*decay));
        let dragged=self.drag.as_ref().and_then(|d|match d.kind {Gesture::Link {start,detached:false} if start.output=>Some((start.node,d.to)),_=>None});
        let detached=self.drag.as_ref().and_then(|d|match d.kind {Gesture::Link {start,detached:true}=>Some(start),_=>None});
        let hidden_by_drag=|l:&Link|detached.is_some_and(|p|if p.output{l.from==p}else{l.to==p});
        let transient=(graph.overlays&&!graph.zones.is_empty()&&(movement!=Vec2::ZERO||decay>0.||dragged.is_some()))
            .then(||zone::outlines(&graph.zones,&graph.cards,offset,dragged));
        let outlines=transient.as_deref().unwrap_or(&graph.outlines);
        self.visible_zones.clear();
        if graph.overlays {
            if transient.is_some() {
                self.visible_zones.extend(outlines.iter().enumerate().filter_map(|(i,o)|o.bounds().intersects(visible).then_some(i)));
            } else {
                graph.zone_index.visit(candidates,|i|self.visible_zones.push(i));
            }
        }
        self.visible.clear();
        graph.card_index.visit(candidates, |i| {
            let card=&graph.cards[i];
            let mut bounds=card.bounds.translate(offset(i));
            if card.preview&&!card.collapsed {bounds.max.y+=card.bounds.width();}
            if bounds.intersects(visible) { self.visible.push(i); }
        });
        self.visible.sort_unstable_by_key(|&i| (!graph.cards[i].frame(), Some(i)==graph.active || graph.cards[i].selected || source==Some(i), i));
        if self.view_changed_at.is_none()&&self.drag.is_none()
            &&canvas.view.zoom>=0.45&&!ui.input(|i|i.pointer.middle_down()) {
            self.previews.fetch(ui,cx,graph,&self.visible);
        }
        let mut behind=self.visible_zones.iter().map(|&i|(outlines[i].bounds().width(),i,true))
            .chain(self.visible.iter().copied().filter(|&i|graph.cards[i].frame()).map(|i|(graph.cards[i].bounds.width(),i,false)))
            .collect::<Vec<_>>();
        behind.sort_unstable_by(|a,b|b.0.total_cmp(&a.0));
        let zone_color=|i:usize|graph.cards.get(graph.zones[i].output).or_else(||graph.cards.get(graph.zones[i].input))
            .map_or(visuals.error_fg_color,|card|appearance::header(&card.kind,card.output_active));
        let mut contours=Vec::with_capacity(self.visible_zones.len());
        for (_,i,is_zone) in behind {
            if is_zone {
                let points=outlines[i].rounded.iter().rev().map(|&p|canvas.screen(p)).collect::<Vec<_>>();
                if points.len()<3{continue;}
                canvas.painter.add(egui::Shape::convex_polygon(points.clone(),zone_color(i).gamma_multiply(0.17),Stroke::NONE));
                contours.push(egui::Shape::closed_line(points,Stroke::new(canvas.view.zoom,zone_color(i))));
            } else {
                draw_card(&canvas,&graph.cards[i],offset(i),graph,i,visuals,&mut self.labels,None);
            }
        }
        canvas.painter.extend(contours);
        let dense=graph.cards.len()>=512&&graph.card_index.bounds().is_some_and(|r|viewport_world.contains_rect(r));
        let retained=dense&&movement==Vec2::ZERO&&decay==0.&&detached.is_none()&&self.retained_wires.draw(&canvas,graph,visuals);
        if !retained {
            let mut noodles=[egui::Mesh::default(),egui::Mesh::default()];
            graph.link_index.visit(candidates,|i|{
                if !hidden_by_drag(&graph.links[i])
                    && let Some((wire,raised))=node_wire(graph,&graph.links[i],offset,viewport_world,visuals) {
                    let extent=wire.points.into_iter().fold(Rect::NOTHING,|r,p|r.union(Rect::from_min_max(p,p)));
                    if extent.expand(5.).intersects(visible) {wire.draw(&canvas,&mut noodles[usize::from(raised)]);}
                }
            });
            for mesh in noodles.into_iter().filter(|m|!m.indices.is_empty()){canvas.painter.add(egui::Shape::mesh(mesh));}
        }
        let retained=dense&&movement==Vec2::ZERO&&decay==0.
            &&self.retained.draw(&canvas,graph,visuals,&mut self.labels);
        if !retained||canvas.view.zoom>=0.45&&!self.previews.images.is_empty() {
            for &i in &self.visible {
                let card=&graph.cards[i];
                if card.frame(){continue;}
                let preview=if card.preview{self.previews.images.get(&card.name).and_then(Option::as_ref)}else{None};
                if !retained {
                    draw_card(&canvas,card,offset(i),graph,i,visuals,&mut self.labels,preview);
                } else if let Some(preview)=preview.filter(|_|!card.collapsed) {
                    draw_preview(&canvas.painter,preview,preview_area(canvas.rect(card.bounds),canvas.view.zoom));
                }
            }
        }
        if let Some(d)=&self.drag {
            match d.kind {
                Gesture::Link {start,detached} => {
                    let direction=Some(if detached{start.output}else{!start.output});
                    let target=graph.hit_port(d.to,10.0/canvas.view.zoom,direction).filter(|p|p.node!=start.node);
                    let cursor=target.map_or(d.to,|p|graph.socket(p).at);
                    let draw=|port:Port| {
                        let socket=graph.socket(port);
                        let ends=if port.output { (socket.at,cursor) } else { (cursor,socket.at) };
                        let ink=if graph.overlays&&graph.wire_colors {socket_color(&socket.kind)}else{appearance::WIRE_INNER};
                        wire::dragged(&canvas,ends,graph.curving,Stroke::new(2.0,ink));
                    };
                    if detached {
                        for link in graph.links.iter().filter(|l|!l.hidden&&hidden_by_drag(l)){
                            draw(if start.output{link.to}else{link.from});
                        }
                    } else {
                        draw(start);
                    }
                }
                Gesture::Box => {
                    let rect=canvas.rect(Rect::from_two_pos(d.from,d.to));
                    canvas.painter.rect_filled(rect,0.0,visuals.selection.bg_fill.gamma_multiply(0.4));
                    canvas.painter.rect_stroke(rect,0.0,visuals.selection.stroke,StrokeKind::Inside);
                }
                Gesture::Swap(index)=>{
                    let l=&graph.links[index];
                    let a=graph.socket(l.from).at;
                    let b=graph.socket(l.to).at;
                    wire::dragged(&canvas,(a,pos2(b.x,d.to.y)),graph.curving,Stroke::new(2.,visuals.selection.stroke.color));
                }
                Gesture::Path(id)=>{
                    let mut points=d.path.iter().map(|&p|canvas.screen(p)).collect::<Vec<_>>();
                    if id=="node.select_lasso"&&points.len()>2 {points.push(points[0]);}
                    canvas.painter.line(points,Stroke::new(1.0,Color32::WHITE));
                }
                Gesture::Circle=>{
                    canvas.painter.circle_stroke(canvas.screen(d.to),25.0,Stroke::new(1.0,Color32::WHITE));
                }
                Gesture::Move(_) => {}
            }
        }
        if let Some(session)=crate::view3d::Session::get(ui.ctx(),cx.client.window()){
            let rect=canvas.response.rect;
            if let Some(draw)=self.python_draw.update(ui,cx,"NODE_EDITOR",rect,||{
                let min=canvas.world(rect.left_bottom());
                let max=canvas.world(rect.right_top());
                json!({"view2d":[min.x,min.y,max.x,max.y]})
            }){
                draw.overlay(&canvas.painter,rect,canvas.response.id,session.format);
            }
        }
        self.draw_add_menu(ui,cx,&canvas);
        if crate::redraw_trace::enabled("nodes")
            && let Some(card) = self.visible.iter().map(|&i| &self.graph.cards[i]).find(|c| !c.frame() && !c.reroute())
        {
            crate::redraw_trace::drawn(ui, "nodes", cx.area, &card.title);
        }
        self.search_ui(ui,cx,&canvas);
        self.inline_ui(ui,cx);
    }

    fn draw_add_menu(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,canvas:&Canvas){
        let Some(at)=self.add_menu else{return;};
        let term=ui.input_mut(|input|{
            let mut term=String::new();
            input.events.retain(|event|{
                if let egui::Event::Text(text)=event
                    && text.chars().any(|c|!c.is_whitespace()&&!c.is_control())
                {
                    term.push_str(text);
                    false
                }else{true}
            });
            term
        });
        if !term.is_empty(){
            let mut search=Search::new(at,None);
            search.term=term;
            self.add_menu=None;
            self.search=Some(search);
            return;
        }
        let pos=canvas.screen(at);
        let result=egui::Area::new(ui.make_persistent_id("node-add-menu")).order(egui::Order::Foreground)
            .fixed_pos(pos).show(ui.ctx(),|ui|{
                egui::Frame::popup(ui.style()).show(ui,|ui|{
                    ui.set_min_width(180.0);
                    crate::layout_data::menu(ui,cx,"NODE_MT_add").1
                }).inner
            });
        if let Some(action)=result.inner {
            self.add_menu=None;
            if action.id=="wm.search_single_menu"{self.search=Some(Search::new(at,None));}
            else {
                let params=self.add_params(cx.area,&action.id,action.args,at,action.context.get("asset").cloned().unwrap_or(Value::Null));
                self.place(cx,&ADD,params,at,None);
            }
        } else if ui.input(|i|i.key_pressed(Key::Escape))||result.response.clicked_elsewhere() {
            self.add_menu=None;
        }
    }


    fn asset_libraries(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,at:Pos2) {
        ui.menu_button("Asset Libraries",|ui|{
            self.inventory.menu(ui,&self.graph.kind,|asset|self.add(cx,Add::Asset(asset),at));
            ui.separator();
            if ui.button("Refresh Local Libraries").clicked(){
                self.inventory.refresh(ui,cx);
                self.thumbnails=Thumbnails::default();
            }
            if ui.button("Refresh Online Libraries").clicked(){self.inventory.refresh_online(cx);}
        });
    }

    fn asset_shelf(&mut self,ui:&mut Ui,cx:&mut Cx<'_>) {
        let at=self.last_mouse.unwrap_or(self.view.center);
        let rect=ui.available_rect_before_wrap();
        let header=Rect::from_min_size(rect.min,vec2(rect.width(),24.0));
        let items=Rect::from_min_max(header.left_bottom(),rect.max);
        cx.register_region("ASSET_SHELF_HEADER",header);
        cx.register_region("ASSET_SHELF",items);
        let mut bar=regions::overlay(ui,header,"node-asset-shelf-header",1.0);
        bar.painter().rect_filled(header,0.0,Color32::from_gray(39));
        bar.horizontal_centered(|ui| {
            self.asset_libraries(ui,cx,at);
            for category in ["All","Camera & Lens Effects","Creative","Utilities"] {
                let value=if category=="All"{""}else{category};
                if ui.selectable_label(self.shelf_category==value,category).clicked(){self.shelf_category=value;}
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center),|ui|{
                ui.add_space(4.0);
                ui.add(egui::TextEdit::singleline(&mut self.shelf_filter).hint_text("Search").desired_width(152.0));
            });
        });
        let term=self.shelf_filter.to_lowercase();
        let matched=|name:&str,catalog:&str|(self.shelf_category.is_empty()||catalog.split('/').next()==Some(self.shelf_category))
            &&(term.is_empty()||name.to_lowercase().contains(&term)||catalog.to_lowercase().contains(&term));
        let bundles=menu().iter().filter(|entry|entry.id=="node.add_group_asset"&&entry.kind==self.graph.kind&&
            !matches!(entry.label,"Combine Cylindrical"|"Combine Spherical"|"Separate Cylindrical"|"Separate Spherical"|
                "3D to Screen Space"|"Screen to 3D Space"|"Project with Depth"|"Transform and Project")&&matched(entry.label,entry.path));
        let disk=self.inventory.iter(&self.graph.kind).filter(|a|matched(&a.name,&a.catalog)).map(Add::Asset);
        let entries=bundles.map(Add::Entry).chain(disk).collect::<Vec<_>>();
        static ESSENTIAL:LazyLock<Option<(&Path,PathBuf)>>=LazyLock::new(||crate::editors::files::essentials_root()
            .map(|root|(root,root.join("nodes/compositing_nodes_essentials.blend"))));
        let essential=ESSENTIAL.as_ref().map(|(root,file)|(*root,file.as_path()));
        let thumbnails=&mut self.thumbnails;
        let mut picked=None;
        let mut shelf=regions::overlay(ui,items,"node-asset-shelf-items",1.0);
        ScrollArea::horizontal().id_salt("node-asset-shelf").show_viewport(&mut shelf,|ui,viewport| {
            const STRIDE:f32=57.0;
            let start=(viewport.left()/STRIDE).floor().max(0.0) as usize;
            let end=((viewport.right()/STRIDE).ceil() as usize).min(entries.len());
            let visible=entries.get(start..end).unwrap_or(&[]);
            thumbnails.prepare(ui,cx,visible.iter().filter_map(|&entry|entry.preview_file(essential).map(|(root,path)|(root,path,entry.label()))));
            ui.spacing_mut().item_spacing.x=STRIDE-52.0;
            ui.horizontal(|ui| {
                ui.add_space(start as f32*STRIDE);
                for &entry in visible {
                    let name=entry.label();
                    let (tile,response)=ui.allocate_exact_size(Vec2::splat(52.0),egui::Sense::click());
                    if response.hovered(){ui.painter().rect_filled(tile,2.0,Color32::from_gray(65));}
                    if let Some(texture)=entry.preview_file(essential).and_then(|(_,path)|thumbnails.get(path,name)) {
                        draw_preview(ui.painter(),texture,tile);
                    } else if let Some(icon)=crate::layout_data::icons::image(ui,"NODETREE") {
                        let rect=tile.shrink(15.0);
                        ui.put(rect,icon.fit_to_exact_size(rect.size()));
                    }
                    if response.on_hover_text(name).clicked(){picked=Some(entry);}
                }
                ui.add_space(entries.len().saturating_sub(end) as f32*STRIDE);
            });
        });
        if let Some(entry)=picked {self.add(cx,entry,at);}
    }

    fn search_ui(&mut self, ui: &mut Ui, cx: &mut Cx<'_>, canvas: &Canvas) {
        let Some(mut inspect) = self.search.take() else { return; };
        let p=canvas.screen(inspect.at);
        let mut open=true;
        let mut picked=None;
        if let Some(source)=&mut inspect.source && source.choices.is_none() {
            let key=format!("studio-node-link-search:{}",cx.area);
            let answer=cx.client.query(&key,&DRAG_SEARCH,source.params(cx.area,&self.graph.name,inspect.at));
            source.choices=match answer {
                Some(Ok(data)) if data["serial"].as_u64()==Some(source.serial)=>Some(Ok(list(&data["choices"]).map(owned).collect())),
                Some(Err(err))=>Some(Err(err.clone())),
                _=>None,
            };
        }
        let id=ui.make_persistent_id("node-add-search");
        let graph=&self.graph;
        egui::Window::new(if inspect.source.is_some() {"Link Search"} else {"Add Node"}).id(id).open(&mut open)
            .default_pos(p).default_width(310.0).collapsible(false).show(ui.ctx(),|ui| {
                let field=ui.add(egui::TextEdit::singleline(&mut inspect.term).hint_text("Search nodes"));
                if std::mem::take(&mut inspect.focus) { field.request_focus(); }
                if field.changed() { inspect.cursor=0; }
                let term=inspect.term.to_lowercase();
                let matches=|label:&str,path:&str| {
                    let label=label.to_lowercase(); let path=path.to_lowercase();
                    term.split_whitespace().all(|word| label.contains(word)||path.contains(word))
                };
                let entries=if let Some(source)=&inspect.source {
                    match &source.choices {
                        Some(Ok(choices))=>choices.iter().enumerate().filter(|(_,s)|matches(s,""))
                            .map(|(i,label)|Add::Link(i,label)).collect::<Vec<_>>(),
                        Some(Err(error))=>{ui.colored_label(ui.visuals().error_fg_color,error);return;}
                        None=>{ui.spinner();return;}
                    }
                } else {
                    menu().iter().filter(|e| e.kind==graph.kind && e.allowed(graph) && matches(e.label,e.path)).map(Add::Entry)
                        .chain(graph.groups.iter().filter(|g| matches(g,"Group")).map(|g|Add::Group(g)))
                        .chain(self.inventory.iter(&graph.kind).filter(|a|matches(&a.name,&a.catalog)).map(Add::Asset)).collect::<Vec<_>>()
                };
                if ui.input_mut(|i|i.consume_key(egui::Modifiers::NONE,Key::ArrowDown)) { inspect.cursor=(inspect.cursor+1).min(entries.len().saturating_sub(1)); }
                if ui.input_mut(|i|i.consume_key(egui::Modifiers::NONE,Key::ArrowUp)) { inspect.cursor=inspect.cursor.saturating_sub(1); }
                if field.lost_focus() && ui.input(|i|i.key_pressed(Key::Enter)) { picked=entries.get(inspect.cursor).copied(); }
                if entries.is_empty() { ui.weak("No matching nodes"); }
                let row=ui.spacing().interact_size.y;
                ScrollArea::vertical().max_height(300.0).show_rows(ui,row,entries.len(),|ui,rows| {
                    for i in rows {
                        let action=entries[i];
                        let res=ui.selectable_label(i==inspect.cursor,action.label());
                        if let Add::Asset(asset)=action
                            && let Some((root,path))=asset.preview_file()
                            && res.hovered()
                        {
                            self.thumbnails.prepare(ui,cx,std::iter::once((root,path,asset.name.as_str())));
                            if let Some(texture)=self.thumbnails.get(path,&asset.name) {
                                egui::Tooltip::for_widget(&res).show(|ui|{
                                    ui.image((texture.id(),Vec2::splat(64.0)));
                                });
                            }
                        }
                        if res.clicked() { picked=Some(action); }
                    }
                });
            });
        if let Some(action)=picked {
            if let (Add::Link(index,label),Some(source))=(action,&inspect.source) {
                let mut params=source.params(cx.area,&self.graph.name,inspect.at);
                params["index"]=json!(index);
                params["label"]=json!(label);
                self.place(cx,&DRAG_SEARCH,params,inspect.at,None);
            } else if let Some((id,args,asset))=Self::add_args(action) {
                let params=self.add_params(cx.area,id,args,inspect.at,asset);
                self.place(cx,&ADD,params,inspect.at,self.asset_root(action));
            }
        } else if open && !ui.input(|i|i.key_pressed(Key::Escape)) { self.search=Some(inspect); }
    }

    fn inline_ui(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        let Some(mut edit)=self.inline.take() else { return; };
        let Some(n)=self.graph.cards.get(edit.node) else { return; };
        let (label,socket,output,field,choices,image)=match edit.target {
            InlineTarget::Socket{index,output}=>{
                let Some(socket)=n.sockets(output).get(index) else {return;};
                (&socket.name,Some(&socket.id),output,"default_value",&socket.choices,false)
            }
            InlineTarget::Option(index)=>{
                let Some(o)=n.options.get(index) else{return;};
                (&o.label,None,false,o.id.as_str(),&o.choices,o.image)
            }
        };
        let mut open=true;
        let mut apply=false;
        egui::Window::new(label).id(ui.make_persistent_id("node-inline-property")).open(&mut open).collapsible(false).show(ui.ctx(),|ui| {
            if !choices.is_empty()||image {
                let values=image.then_some(("", "None")).into_iter()
                    .chain(choices.iter().map(|(id,caption)|(id.as_str(),caption.as_str())));
                egui::ScrollArea::vertical().max_height(260.).show(ui,|ui|{
                    for (id,caption) in values {
                        if ui.selectable_label(edit.value==id,caption).clicked(){edit.value=id.into();apply=true;}
                    }
                });
            } else {
                edit_value(ui,&mut edit.value,&[]);
                apply=ui.button("Apply").clicked()||ui.input(|i|i.key_pressed(Key::Enter));
            }
        });
        if apply {
            cx.client.edit("Node property",&SET,json!({"area":cx.area,"tree":self.graph.name,"node":n.name,
                "socket":socket,"output":output,"field":field,"image":image,"value":edit.value}));
        } else if open && !ui.input(|i|i.key_pressed(Key::Escape)) { self.inline=Some(edit); }
    }

}

impl Editor for Node {
    fn space(&self) -> Space { self.space }
    fn transform_active(&self)->bool {self.placement.is_some()}
    fn active_tool_keymap(&self)->Option<&'static str>{
        Some(match self.tool.as_str(){
            "builtin.select"=>"Node Tool: Tweak",
            "builtin.select_box"=>"Node Tool: Select Box",
            "builtin.select_circle"=>"Node Tool: Select Circle",
            "builtin.select_lasso"=>"Node Tool: Select Lasso",
            "builtin.links_cut"=>"Node Tool: Links Cut",
            "builtin.links_mute"=>"Node Tool: Mute Links",
            "builtin.add_reroute"=>"Node Tool: Add Reroute",
            _=>return None,
        })
    }
    fn owns_pointer_binding(&self,id:&str)->bool{
        matches!(id,"node.select"|"node.select_box"|"node.select_circle"|"node.select_lasso"|"node.links_cut"|"node.links_mute"|"node.add_reroute")
    }
    fn begin_editor_transform(&mut self,id:&str,args:&Value,region:&'static str,_origin:Option<Pos2>,
        _release:Option<PointerButton>)->bool
    {
        // The view is the studio's own; these frame it instead of the daemon.
        match id {
            "node.view_all"=>self.fit=Some(false),
            "node.view_selected"=>self.fit=Some(true),
            "wm.call_menu" if region=="WINDOW"&&args["name"]=="NODE_MT_add"=>{
                if !self.graph.readonly {self.add_menu=Some(self.last_mouse.unwrap_or(self.view.center));}
            }
            _=>return false,
        }
        true
    }
    fn body(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        self.sync(ui,cx);
        self.inventory.sync(ui,cx);
        self.workspace(ui,cx);
    }
}

impl Node {
    fn workspace(&mut self, ui:&mut Ui,cx:&mut Cx<'_>) {
        let window=ui.available_rect_before_wrap();
        let shelf=if self.shelf&&self.graph.kind=="CompositorNodeTree" {
            Rect::from_min_max(pos2(window.left(),(window.bottom()-83.0).max(window.top())),window.max)
        } else {Rect::NOTHING};
        let above_shelf=if shelf.is_positive(){Rect::from_min_max(window.min,pos2(window.right(),shelf.top()))}else{window};
        let regions=Regions::new(cx,above_shelf,self.sidebar,self.toolbar);
        let [side,tools]=regions.blocked();
        self.surface(ui,cx,&[side,tools,shelf]);
        if self.graph.show_path&&self.graph.overlays&&!self.graph.name.is_empty() {
            let left=if tools.is_positive(){tools.right()}else{window.left()};
            let right=if side.is_positive(){side.left()}else{window.right()};
            let path=Rect::from_min_max(pos2(left+16.0,window.top()+10.0),pos2(right,window.top()+34.0));
            if path.is_positive() {
                regions::overlay(ui,path,"node-path",1.0).horizontal(|ui|self.breadcrumbs(ui,cx));
            }
        }
        regions.draw_sidebar(ui,cx,&mut self.sidebar_category);
        regions.draw_toolbar(ui,cx,"NODE_EDITOR",&self.tool,NODE_TOOLS);
        regions.action_zone(ui,cx,above_shelf);
        if shelf.is_positive() {
            cx.register_region("ASSET_SHELF",shelf);
            let mut shelf_ui=regions::overlay(ui,shelf,"node-shelf",1.0);
            shelf_ui.painter().rect_filled(shelf,0.0,Color32::from_gray(47));
            self.asset_shelf(&mut shelf_ui,cx);
        }
    }

    fn breadcrumbs(&self,ui:&mut Ui,cx:&mut Cx<'_>) {
        let g=&self.graph;
        use crate::layout_data::icons;
        let separator=|ui:&mut Ui|{icons::label(ui,"RIGHTARROW","");};
        if g.kind=="ShaderNodeTree"&&g.shader=="OBJECT" {
            if !g.owner[0].is_empty() { icons::label(ui,"OBJECT_DATA",&g.owner[0]); separator(ui); }
            if !g.light&&!g.owner[1].is_empty() { icons::label(ui,"MESH_DATA",&g.owner[1]); separator(ui); }
        }
        let root_icon=match g.shader.as_str() {"WORLD"=>"WORLD","LINESTYLE"=>"LINE_DATA",_ if g.light=>"LIGHT",_=>"MATERIAL"};
        let name=g.path.first().filter(|s|!s.is_empty()).or_else(||(!g.owner[2].is_empty()).then_some(&g.owner[2])).unwrap_or(&g.name);
        let back=|ui:&mut Ui,cx:&mut Cx<'_>,icon:&str,name:&str,i:usize|{
            let item=icons::rich(ui,icon,name);
            if ui.add(egui::Button::new(item).frame(false)).clicked() {self.op(cx,"node.tree_path_parent",json!({"parent_tree_index":i}));}
        };
        let root_icon=match g.kind.as_str() {"GeometryNodeTree"=>"GEOMETRY_NODES","CompositorNodeTree"=>"SCENE_DATA","TextureNodeTree"=>"TEXTURE",_=>root_icon};
        if g.path.len()<=1 {icons::label(ui,root_icon,name);} else {
            back(ui,cx,root_icon,name,0);
            for (i,name) in g.path.iter().enumerate().skip(1) {
                separator(ui);
                if i+1==g.path.len() {icons::label(ui,"NODETREE",name);} else{back(ui,cx,"NODETREE",name,i);}
            }
        }
    }
}

fn place_panels(card:&mut Card,data:&Value,origin:Pos2,out:usize) {
    let Some(rows)=data.as_array().filter(|rows|!rows.is_empty()) else{return;};
    let members=rows.iter().flat_map(|panel|list(&panel["sockets"]).filter_map(Value::as_str)).collect::<std::collections::HashSet<_>>();
    let mut end=origin.y-24.0-out as f32*22.0;
    let mut last_header=false;
    let mut empty=out==0;
    for socket in card.input.iter_mut().filter(|p|!p.hidden&&!members.contains(p.id.as_str())) {
        socket.at.y=end-10.0;
        end-=socket.rows();
        empty=false;
    }
    if !empty {end+=2.0;}
    let index=card.input.iter().enumerate().map(|(i,p)|(p.id.as_str(),i)).collect::<HashMap<_,_>>();
    let mut moves=Vec::new();
    let mut states=HashMap::<i64,(usize,Option<f32>)>::new();
    for panel in rows {
        let Some(id)=panel["id"].as_i64() else{continue;};
        let (depth,collapsed_into)=panel["parent"].as_i64().and_then(|id|states.get(&id)).map_or((0,None),|(d,y)|(d+1,*y));
        let closed=flag(&panel["collapsed"]);
        let y=collapsed_into.unwrap_or_else(|| {
            end-=if empty{4.0}else if last_header{10.0}else{6.0};
            let center=end-5.0;
            end-=10.0;
            card.panels.push(NodePanel {id,title:owned(&panel["title"]),closed,depth,y:center});
            last_header=true;
            empty=false;
            center
        });
        let collapsed_into=collapsed_into.or(closed.then_some(y));
        states.insert(id,(depth,collapsed_into));
        for name in list(&panel["sockets"]).filter_map(Value::as_str) {
            let Some(&i)=index.get(name) else{continue;};
            if card.input[i].hidden {continue;}
            let y=collapsed_into.unwrap_or_else(||{
                end-=if last_header{6.0}else{2.0};
                let y=end-10.0;
                end-=card.input[i].rows()-2.0;
                last_header=false;
                y
            });
            moves.push((i,y,collapsed_into.is_some()));
        }
    }
    for (i,y,folded) in moves {card.input[i].at.y=y;card.input[i].folded=folded;}
    card.bounds.min.y=end-if last_header{8.0}else{4.0};
}

fn insert_animation(graph:&Graph,next:&Value,source:usize,drag:Vec2,time:f64)->Option<OffsetAnimation> {
    let old=graph.cards.iter().enumerate().map(|(i,card)|(card.name.as_str(),i)).collect::<HashMap<_,_>>();
    let mut from=HashMap::new();
    let mut extent=Vec2::ZERO;
    for (index,row) in list(&next["nodes"]).enumerate() {
        let Some(&i)=old.get(s(&row[0])) else{continue;};
        let card=&graph.cards[i];
        let old_pos=if card.reroute(){card.bounds.center()}else if card.collapsed {
            pos2(card.bounds.left(),card.bounds.center().y+10.)
        } else {pos2(card.bounds.left(),card.bounds.bottom())};
        let Some(new_pos)=point(&row[3]) else{continue;};
        let expected=old_pos+if graph.shifts(i,Some(source)){drag}else{Vec2::ZERO};
        let dx=expected.x-new_pos.x;
        if dx.abs()>0.01 {
            extent.x=extent.x.max(dx.abs());
            from.insert(index,vec2(dx,0.));
        }
    }
    (!from.is_empty()).then_some(OffsetAnimation {from,extent,started:time})
}

#[derive(Default)]
struct PreviewCache {
    generation:u64,
    pending:Option<(String,u64)>,
    images:HashMap<String,Option<TextureHandle>>,
}

impl PreviewCache {
    fn clear(&mut self) {self.generation=self.generation.wrapping_add(1);self.images.clear();}

    fn fetch(&mut self,ui:&Ui,cx:&mut Cx<'_>,graph:&Graph,visible:&[usize]) {
        if self.pending.is_none() {
            let candidates=visible.iter().map(|&i|&graph.cards[i]).filter(|c|c.preview&&!c.collapsed).take(256);
            let Some(next)=candidates.clone().find(|c|!self.images.contains_key(&c.name))else{return;};
            if self.images.len()>=256 {
                let names=candidates.map(|c|c.name.as_str()).collect::<std::collections::HashSet<_>>();
                self.images.retain(|name,_|names.contains(name.as_str()));
            }
            self.pending=Some((next.name.clone(),self.generation));
        }
        let Some((name,serial))=&self.pending else{return;};
        let key=format!("studio-node-preview:{}",cx.area);
        let Some(result)=cx.client.query(&key,&PREVIEW,json!({"area":cx.area,"tree":graph.name,"node":name,"serial":serial}))else{return;};
        if *serial==self.generation {
            let texture=if let Ok(value)=result && value["serial"].as_u64()==Some(*serial) {
                let data=&value["image"];
                let size=[data["width"].as_u64().unwrap_or(0) as usize,data["height"].as_u64().unwrap_or(0) as usize];
                size[0].checked_mul(size[1]).filter(|&n|n>0).and_then(|n|n.checked_mul(4))
                    .and_then(|n|super::image::base64(s(&data["rgba"]),n))
                    .map(|pixels|ui.ctx().load_texture(format!("{key}:{name}"),
                        ColorImage::from_rgba_unmultiplied(size,&pixels),TextureOptions::LINEAR))
            } else {None};
            self.images.insert(name.clone(),texture);
        }
        self.pending=None;
        cx.client.invalidate(&key);
        ui.ctx().request_repaint();
    }
}

const NODE_TOOLS:&[&[regions::Tool]]=&[
    regions::SELECT,&[],regions::ANNOTATE,&[],
    &[regions::tool("builtin.links_cut","Links Cut","UNLINKED")],
    &[regions::tool("builtin.links_mute","Mute Links","HIDE_ON")],
    &[regions::tool("builtin.add_reroute","Add Reroute","NODETREE")],
];

fn node_view(bounds:Rect, viewport:Vec2)->View {
    let w=bounds.width().max(f32::MIN_POSITIVE);
    let h=bounds.height().max(f32::MIN_POSITIVE);
    // When no prior mask is available, View2D expands one axis to keep the aspect.
    let zoom=(viewport.x/w).min(viewport.y/h).clamp(0.05,2.31);
    View {center:bounds.center(),zoom}
}

fn frame_nodes(mut bounds:Rect,viewport:Vec2)->Option<View>{
    if !bounds.is_positive()||viewport.x<=0.0||viewport.y<=0.0 {return None;}
    let aspect=viewport.x/viewport.y;
    if aspect<bounds.width()/bounds.height() {
        let margin=bounds.width()/aspect*0.25;
        bounds.min.y-=margin;
        bounds.max.y+=margin;
    } else {
        let margin=bounds.height()*aspect*0.25;
        bounds.min.x-=margin;
        bounds.max.x+=margin;
    }
    Some(node_view(Rect::from_center_size(bounds.center(),bounds.size()*1.1),viewport))
}

fn view_bounds(value:&Value)->Option<Rect> {
    let [left,right,bottom,top]=[0,1,2,3].map(|i|value[i].as_f64().unwrap_or(f64::NAN) as f32);
    let bounds=Rect::from_min_max(pos2(left,bottom),pos2(right,top));
    (bounds.is_finite()&&bounds.is_positive()).then_some(bounds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_nodes_pads_the_short_axis_before_fitting() {
        let bounds=Rect::from_min_max(pos2(0.0,-300.0),pos2(600.0,0.0));
        let view=frame_nodes(bounds,vec2(1280.0,800.0)).unwrap();
        assert_eq!(view.center,pos2(300.0,-150.0));
        assert!((800.0/view.zoom-536.25).abs()<0.001);
    }

    #[test]
    fn view_bounds_rejects_an_uninitialized_saved_region() {
        assert!(view_bounds(&json!([225.0,225.0,null,null])).is_none());
    }
}

#[derive(Default)]
struct LabelCache {
    pixels_per_point:f32,
    galleys:HashMap<u16,HashMap<String,Arc<egui::Galley>>>,
    count:usize,
}

impl LabelCache {
    fn begin(&mut self, ui:&Ui) {
        let dpi=ui.ctx().pixels_per_point();
        if self.pixels_per_point!=dpi || self.count>32_768 {
            self.pixels_per_point=dpi;
            self.galleys.clear();
            self.count=0;
        }
    }

    fn draw(&mut self,p:&egui::Painter,at:Pos2,align:Align2,text:&str,color:Color32)->Rect {
        self.draw_at_size(p,at,align,text,color,12)
    }
    fn draw_at_size(&mut self,p:&egui::Painter,at:Pos2,align:Align2,text:&str,color:Color32,size:u16)->Rect {
        let galleys=self.galleys.entry(size).or_default();
        let galley=if let Some(v)=galleys.get(text) {Arc::clone(v)} else {
            let v=p.layout_no_wrap(text.to_owned(),FontId::proportional(f32::from(size)),Color32::PLACEHOLDER);
            galleys.insert(text.to_owned(),Arc::clone(&v));
            self.count+=1;
            v
        };
        let rect=align.anchor_size(at,galley.size());
        p.galley(rect.min,galley,color);
        rect
    }
}

fn node_wire(graph:&Graph,link:&Link,offset:impl Fn(usize)->Vec2,view:Rect,v:&egui::Visuals)->Option<(Wire,bool)> {
    let from=graph.socket(link.from);
    let to=graph.socket(link.to);
    if link.hidden||from.hidden||to.hidden{return None;}
    let a=from.at+offset(link.from.node);
    let b=to.at+offset(link.to.node)+vec2(0.,link.y);
    let selected=graph.cards[link.from.node].selected||graph.cards[link.to.node].selected;
    let ink=appearance::WIRE_SELECTED;
    let fill=if link.invalid||link.muted {[v.error_fg_color;2]}
        else if link.flags&33==1 {[appearance::ACTIVE;2]}
        else if graph.overlays&&graph.wire_colors {[socket_color(&from.kind),socket_color(&to.kind)]}
        else {[appearance::WIRE_INNER;2]};
    let outline=if link.invalid{v.error_fg_color}else{appearance::WIRE};
    Some((Wire {points:wire_points(a,b,graph.curving),fill,outline,selection:selected.then_some(ink),
        highlight:(link.flags&8!=0).then_some(appearance::ACTIVE),field:link.field,muted:link.muted,
        arrow:graph.cards[link.from.node].reroute()&&graph.cards[link.to.node].reroute(),gizmo:link.gizmo,
        dim:wire::dim(view,a,b,link.flags,selected),dash_alpha:graph.dash_alpha},selected||link.flags&8!=0))
}

fn draw_card(c:&Canvas,card:&Card,offset:Vec2,g:&Graph,id:usize,v:&egui::Visuals,labels:&mut LabelCache,preview:Option<&TextureHandle>) {
    paint_card(&c.painter,c.view.zoom,card,|p|c.screen(p+offset),g.active==Some(id),g.overlays,g.timing,
        v,labels,preview,c.view.zoom>0.2,c.view.zoom>=0.45,c.view.zoom>=0.4);
}

fn paint_card(painter:&egui::Painter,zoom:f32,card:&Card,screen:impl Fn(Pos2)->Pos2,active:bool,overlays:bool,timing:bool,
    v:&egui::Visuals,labels:&mut LabelCache,preview:Option<&TextureHandle>,readable:bool,show_preview:bool,badges:bool) {
    let rect=Rect::from_two_pos(screen(card.bounds.min),screen(card.bounds.max));
    use appearance::{ACTIVE,BODY,NORMAL_OUTLINE,SELECTED,WIRE};
    let border=if card.selected {if active{ACTIVE}else{SELECTED}} else {NORMAL_OUTLINE};
    let mut head=appearance::header(&card.kind,card.output_active||card.viewer);
    let text=Color32::from_gray(230);
    let size=(11.0*zoom).round().max(1.0) as u16;
    if card.reroute() {
        if let Some(p)=card.input.first().or_else(||card.output.first()) {
            p.shape.draw(painter,rect.center(),(5.0*zoom).max(1.0),0.0,false,socket_color(&p.kind),
                if card.selected{ACTIVE}else{WIRE});
        }
        if readable&&!card.label.is_empty() {
            labels.draw_at_size(painter,rect.center_top()-vec2(0.0,2.0*zoom),Align2::CENTER_BOTTOM,&card.label,text,size);
        }
        return;
    }
    let radius=4.5*zoom;
    if card.frame() {
        let frame=card.color.unwrap_or(Color32::from_gray(15));
        painter.rect_filled(rect,radius,frame.gamma_multiply(0.8));
        painter.rect_stroke(rect,radius,Stroke::new(1.0,border),StrokeKind::Outside);
        if readable&&!card.label.is_empty() {
            let label_size=(card.frame_label_size*zoom).round().max(1.0) as u16;
            labels.draw_at_size(&painter.with_clip_rect(rect),rect.center_top()+vec2(0.0,7.0*zoom),Align2::CENTER_TOP,
                &card.label,text,label_size);
        }
        return;
    }
    if card.collapsed {head=card.color.unwrap_or(head);}
    if card.muted {head=head.lerp_to_gamma(WIRE,0.6);}
    if !card.collapsed {
        let body=card.color.unwrap_or(BODY);
        painter.rect_filled(rect,radius,if card.muted{body.lerp_to_gamma(WIRE,0.8).gamma_multiply(0.8)}else{body});
    }
    let header_y=if card.collapsed{rect.center().y}else{rect.top()+10.0*zoom};
    let head_rect=if card.collapsed {rect}else{
        Rect::from_min_max(rect.min,pos2(rect.right(),(rect.top()+20.0*zoom).min(rect.bottom())))
    };
    let corner=(radius.round() as u8).max(1);
    let rounding=if card.collapsed {egui::CornerRadius::same(corner)}else{
        egui::CornerRadius {nw:corner,ne:corner,sw:0,se:0}
    };
    painter.rect_filled(head_rect,rounding,head);
    painter.rect_stroke(rect,radius,Stroke::new(1.0,border),StrokeKind::Outside);
    if readable {
        let painter=painter.with_clip_rect(head_rect.shrink2(vec2(4.0,0.0)));
        chevron(&painter,pos2(rect.left()+13.0*zoom,header_y),4.0*zoom,card.collapsed,text);
        labels.draw_at_size(&painter,pos2(rect.left()+25.0*zoom,header_y),Align2::LEFT_CENTER,&card.title,text,size);
    }
    if card.preview&&!card.collapsed&&show_preview {
        let area=preview_area(rect,zoom);
        if let Some(texture)=preview { draw_preview(painter,texture,area); }
    }
    if readable {
        for option in &card.options {
            let y=screen(pos2(card.bounds.left(),option.y)).y;
            let field=Rect::from_min_max(pos2(rect.left()+10.*zoom,y-9.*zoom),pos2(rect.right()-10.*zoom,y+9.*zoom));
            let paint=painter.with_clip_rect(rect);
            if let Some(checked)=option.value.as_bool() {
                let check=Rect::from_min_size(field.left_center()-vec2(0.0,6.0*zoom),Vec2::splat(12.0*zoom));
                checkmark(&paint,check,checked,text,zoom);
                labels.draw_at_size(&paint,field.left_center()+vec2(17.*zoom,0.),Align2::LEFT_CENTER,&option.label,text,size);
            } else {
                let menu=option.image||!option.choices.is_empty();
                let split=option.id=="image.colorspace_settings.name"||option.id=="image.alpha_mode";
                let field=if split {
                    labels.draw_at_size(&paint,field.left_center(),Align2::LEFT_CENTER,&option.label,text,size);
                    Rect::from_min_max(pos2(field.left()+field.width()/3.0,field.top()),field.max)
                } else {field};
                paint.rect_filled(field,3.*zoom,if menu{Color32::from_gray(38)}else{Color32::from_gray(79)});
                let content=paint.with_clip_rect(field.shrink2(vec2(if menu{9.*zoom}else{3.*zoom},0.0)));
                labels.draw_at_size(&content,field.left_center()+vec2(if menu{10.0}else{6.0}*zoom,0.0),
                    Align2::LEFT_CENTER,if split {option.value.as_str().unwrap_or_default()} else {option.caption()},text,size);
                if menu {
                    chevron(&paint,field.right_center()-vec2(7.*zoom,0.),3.*zoom,false,text);
                } else if !split&&option.value.as_str().is_none() {
                    labels.draw_at_size(&content,field.right_center()-vec2(6.*zoom,0.),Align2::RIGHT_CENTER,
                        &option.display_value(),text,size);
                }
            }
        }
        for panel in &card.panels {
            let y=screen(pos2(card.bounds.left(),panel.y)).y;
            let x=rect.left()+(16.0+panel.depth as f32*9.)*zoom;
            let painter=painter.with_clip_rect(rect);
            chevron(&painter,pos2(x,y),4.0*zoom,panel.closed,text);
            labels.draw_at_size(&painter,pos2(x+13.*zoom,y),Align2::LEFT_CENTER,&panel.title,text,size);
        }
    }
    for side in [true,false] {
        for p in card.sockets(side).iter().filter(|p|!p.hidden&&!p.folded) {
            let at=screen(p.at);
            if readable {
                p.shape.draw(painter,at,5.0*zoom,p.span*zoom,p.multi&&!card.collapsed,socket_color(&p.kind),WIRE);
            }
            if card.collapsed || !readable { continue; }
            let dx=10.0*zoom;
            let label=at+vec2(if side {-dx}else{dx},0.0);
            let inline=p.value_label.as_deref();
            let bounds=painter.with_clip_rect(rect);
            let field=Rect::from_min_max(pos2(rect.left()+10.0*zoom,at.y-9.0*zoom),
                pos2(rect.right()-10.0*zoom,at.y+9.0*zoom));
            if p.components>0 {
                labels.draw_at_size(&bounds,label,Align2::LEFT_CENTER,&p.name,text,size);
                let first=field.center().y+COMPONENT_ROW*zoom;
                let stack=Rect::from_min_size(pos2(field.left(),first-COMPONENT_ROW*zoom*0.5),
                    vec2(field.width(),p.components as f32*COMPONENT_ROW*zoom));
                bounds.rect_filled(stack,3.0*zoom,Color32::from_gray(84));
                for (i,value) in list(&p.default).enumerate() {
                    let center=first+i as f32*COMPONENT_ROW*zoom;
                    let row=Rect::from_center_size(pos2(field.center().x,center),vec2(field.width(),COMPONENT_ROW*zoom));
                    if i+1<p.components {
                        bounds.hline(row.x_range(),row.bottom(),Stroke::new(0.6*zoom,Color32::from_gray(42)));
                    }
                    let value=number(value).unwrap_or_default();
                    let value=if p.kind=="ROTATION"{format!("{}°",value.to_degrees())}
                        else if p.name=="Translation"{format!("{value} m")}else{format!("{value:.3}")};
                    let axis=["X","Y","Z","W"].get(i).copied().unwrap_or_default();
                    labels.draw_at_size(&bounds,row.left_center()+vec2(12.0*zoom,0.0),Align2::LEFT_CENTER,axis,text,size);
                    labels.draw_at_size(&bounds,row.right_center()-vec2(12.0*zoom,0.0),Align2::RIGHT_CENTER,&value,text,size);
                }
            } else if let Some(value)=inline {
                let slider=p.factor||matches!(p.id.as_str(),"Metallic"|"Roughness"|"Alpha"|"Diffuse Roughness"|"Coat Weight"|"Coat Roughness"|"Sheen Weight"|"Sheen Roughness");
                if p.kind=="RGBA" {
                    let swatch=if side{field}else{Rect::from_min_max(pos2(rect.center().x,field.top()),field.max)};
                    let channel=|i|number(&p.default[i]).unwrap_or(0.);
                    let srgb=|v:f32|((if v<=0.0031308{12.92*v}else{1.055*v.powf(1.0/2.4)-0.055})*255.).round() as u8;
                    let fill=Color32::from_rgb(srgb(channel(0)),srgb(channel(1)),srgb(channel(2)));
                    bounds.rect_filled(swatch,3.0*zoom,fill);
                    if !side {
                        labels.draw_at_size(&bounds.with_clip_rect(Rect::from_min_max(field.min,pos2(swatch.left()-2.0,field.bottom()))),
                            label,Align2::LEFT_CENTER,&p.name,text,size);
                    }
                } else if let Some(checked)=p.default.as_bool() {
                    let check=Rect::from_min_size(label-vec2(0.,6.0*zoom),Vec2::splat(12.0*zoom));
                    checkmark(&bounds,check,checked,text,zoom);
                    labels.draw_at_size(&bounds,label+vec2(17.0*zoom,0.),Align2::LEFT_CENTER,&p.name,text,size);
                } else if !p.choices.is_empty() {
                    let field=if p.optional_label {field} else {
                        labels.draw_at_size(&bounds,label,Align2::LEFT_CENTER,&p.name,text,size);
                        Rect::from_min_max(pos2(field.left()+field.width()*0.4,field.top()),field.max)
                    };
                    bounds.rect_filled(field,3.0*zoom,Color32::from_gray(40));
                    bounds.rect_stroke(field,3.0*zoom,Stroke::new(zoom,Color32::from_gray(61)),egui::StrokeKind::Inside);
                    let choice=p.choices.iter().find(|(id,_)|id==value).map_or(value,|(_,name)|name);
                    let clip=Rect::from_min_max(field.min,pos2(field.right()-14.0*zoom,field.bottom()));
                    labels.draw_at_size(&bounds.with_clip_rect(clip),field.left_center()+vec2(7.0*zoom,0.0),
                        Align2::LEFT_CENTER,choice,text,size);
                    chevron(&bounds,field.right_center()-vec2(6.0*zoom,0.0),3.0*zoom,false,text);
                } else {
                    bounds.rect_filled(field,3.0*zoom,Color32::from_gray(79));
                    if slider&&let Some(factor)=p.default.as_f64() {
                        let fill=Rect::from_min_max(field.min,pos2(field.left()+field.width()*(factor as f32).clamp(0.0,1.0),field.bottom()));
                        bounds.rect_filled(fill,3.0*zoom,Color32::from_rgb(70,110,168));
                    }
                    let painter=bounds.with_clip_rect(field.shrink2(vec2(4.0*zoom,0.)));
                    if side {
                        labels.draw_at_size(&painter,field.center(),Align2::CENTER_CENTER,value,text,size);
                    } else {
                        labels.draw_at_size(&painter,field.left_center()+vec2(6.0*zoom,0.0),Align2::LEFT_CENTER,&p.name,text,size);
                        labels.draw_at_size(&painter,field.right_center()-vec2(6.0*zoom,0.0),Align2::RIGHT_CENTER,value,text,size);
                    }
                }
            } else {
                labels.draw_at_size(&bounds,label,if side {Align2::RIGHT_CENTER}else{Align2::LEFT_CENTER},&p.name,text,size);
            }
        }
    }
    if overlays&&badges {
        let mut at=head_rect.right_top()-vec2(2.0,2.0);
        for (text,ink) in [(card.time.as_deref().filter(|_|timing),v.weak_text_color()),
            (card.viewer.then_some("Viewer"),v.selection.stroke.color),(card.warning_label.as_deref(),v.warn_fg_color)] {
            if let Some(text)=text {
                let r=labels.draw(painter,at,Align2::RIGHT_BOTTOM,text,ink);
                at.x=r.left()-8.0;
            }
        }
    }
}

fn checkmark(p:&egui::Painter,rect:Rect,checked:bool,ink:Color32,zoom:f32) {
    p.rect_filled(rect,2.0*zoom,if checked{Color32::from_rgb(70,110,168)}else{Color32::from_gray(79)});
    if checked {
        p.line(vec![rect.left_center()+vec2(2.0,0.0)*zoom,rect.center_bottom()-vec2(0.0,3.0)*zoom,
            rect.right_top()+vec2(-2.0,3.0)*zoom],Stroke::new(1.0,ink));
    }
}
fn preview_area(rect:Rect,zoom:f32)->Rect {
    let inset=5.0*zoom;
    let bottom=rect.top()-8.0*zoom;
    Rect::from_min_max(pos2(rect.left()+inset,bottom-rect.width()+2.0*inset),pos2(rect.right()-inset,bottom))
}

fn draw_preview(painter:&egui::Painter,texture:&TextureHandle,area:Rect) {
    let size=texture.size_vec2();
    let ratio=(area.width()/size.x).min(area.height()/size.y);
    let dest=Rect::from_center_size(area.center_bottom()-vec2(0.,size.y*ratio*0.5),size*ratio);
    painter.rect_filled(dest.expand(4.0),4.0,appearance::BODY);
    let step=8.0;
    let rows=(dest.height()/step).ceil() as u32;
    let columns=(dest.width()/step).ceil() as u32;
    let p=painter.with_clip_rect(dest);
    p.rect_filled(dest,0.0,Color32::from_gray(100));
    for y in 0..rows {for x in (y%2..columns).step_by(2) {
        p.rect_filled(Rect::from_min_size(dest.min+vec2(x as f32,y as f32)*step,Vec2::splat(step)),
            0.0,Color32::from_gray(140));
    }}
    p.image(texture.id(),dest,Rect::from_min_max(Pos2::ZERO,pos2(1.,1.)),Color32::WHITE);
}

#[derive(Clone, Copy)]
struct MenuEntry { kind: &'static str, path: &'static str, id: &'static str, label: &'static str, output: &'static str, tests: &'static str, settings: &'static str }
impl MenuEntry {
    fn allowed(&self,g:&Graph)->bool {
        let poll=|tag:&str| match tag {
            ""=>true,"group"=>g.is_group,
            "== SCENE"=>g.subtype.is_empty()||g.subtype=="SCENE","== SEQUENCER"=>g.subtype=="SEQUENCER","== TOOL"=>g.subtype=="TOOL",
            "object_shader_nodes_poll"=>g.shader.is_empty()||g.shader=="OBJECT",
            "object_material_shader_nodes_poll"=>!g.light&&(g.shader.is_empty()||g.shader=="OBJECT"),
            "world_shader_nodes_poll"=>g.shader=="WORLD","line_style_shader_nodes_poll"=>g.shader=="LINESTYLE",
            "object_eevee_shader_nodes_poll"=>g.shader=="OBJECT"&&g.engine=="BLENDER_EEVEE",
            "object_not_eevee_shader_nodes_poll"=>g.shader=="OBJECT"&&g.engine!="BLENDER_EEVEE",
            "not object_light_shader_nodes_poll"=>!g.light||g.shader!="OBJECT",
            "object_material_shader_nodes_poll and (not eevee_shader_nodes_poll)"=>!g.light&&g.shader=="OBJECT"&&g.engine!="BLENDER_EEVEE",
            "object_material_shader_nodes_poll or world_shader_nodes_poll"=>!g.light&&g.shader=="OBJECT"||g.shader=="WORLD",
            "cycles_shader_nodes_poll"=>g.engine=="CYCLES",
            _=>false,
        };
        self.tests.trim_start_matches('?').split('&').all(poll)
    }
}
fn menu()->&'static [MenuEntry] {
    static MENU:LazyLock<Vec<MenuEntry>>=LazyLock::new(||include_str!("../canvas/node_menu.tsv").lines()
        .chain(include_str!("../canvas/node_assets.tsv").lines()).filter(|line|!line.starts_with('#')).filter_map(|line| {
        let mut fields=line.splitn(7,'\t');
        Some(MenuEntry {kind:fields.next()?,path:fields.next()?,id:fields.next()?,label:fields.next()?,output:fields.next()?,tests:fields.next()?,settings:fields.next().unwrap_or_default()})
    }).collect());
    &MENU
}
#[derive(Clone, Copy)]
enum Add<'a> { Entry(&'static MenuEntry), Group(&'a str), Asset(&'a Asset), Link(usize,&'a str) }
impl<'a> Add<'a> {
    fn label(self)->&'a str {
        match self {Self::Entry(e)=>e.label,Self::Group(s)|Self::Link(_,s)=>s,Self::Asset(a)=>&a.name}
    }

    fn preview_file(self,essential:Option<(&'a Path,&'a Path)>)->Option<(&'a Path,&'a Path)> {
        match self {Self::Asset(a)=>a.preview_file(),Self::Entry(_)=>essential,_=>None}
    }
}
impl Search { fn new(at:Pos2,source:Option<LinkSearch>)->Self { Self {at,source,term:String::new(),cursor:0,focus:true} } }
impl LinkSearch {
    fn params(&self,area:usize,tree:&str,at:Pos2)->Value {
        json!({"area":area,"tree":tree,"at":xy(at),"node":self.node,"socket":self.socket,"output":self.output,"serial":self.serial})
    }
}

fn edit_value(ui:&mut Ui,value:&mut Value,choices:&[(String,String)])->bool {
    if let Some(v)=value.as_bool() {
        let mut next=v;
        if ui.checkbox(&mut next,"").changed() { *value=json!(next); return true; }
    } else if let Some(v)=value.as_f64() {
        let mut next=v;
        let r=ui.add(egui::DragValue::new(&mut next).speed(0.02));
        let integer=value.as_i64().is_some();
        if r.changed() { *value=if integer {json!(next.round() as i64)} else {json!(next)}; }
        return r.drag_stopped()||r.lost_focus()||r.changed()&&!r.dragged()&&!r.has_focus();
    } else if let Some(v)=value.as_str() {
        if choices.is_empty() {
            let mut next=v.to_owned();
            let r=ui.text_edit_singleline(&mut next);
            if r.changed() { *value=json!(next); }
            return r.lost_focus();
        }
        let mut chosen=None;
        egui::ComboBox::from_id_salt("enum").selected_text(choices.iter().find(|(id,_)|id==v).map_or(v,|(_,s)|s)).show_ui(ui,|ui| {
            for (id,label) in choices { if ui.selectable_label(id==v,label).clicked() { chosen=Some(id); } }
        });
        if let Some(chosen)=chosen { *value=json!(chosen); return true; }
    } else if let Some(a)=value.as_array_mut() {
        let mut commit=false;
        for (i,v) in a.iter_mut().enumerate() { ui.push_id(i,|ui|commit|=edit_value(ui,v,&[])); }
        return commit;
    }
    false
}
fn display(v:&Value)->String {
    if let Some(n)=v.as_f64() {format!("{n:.3}")}
    else if let Some(s)=v.as_str() {s.to_owned()}
    else if let Some(a)=v.as_array() {a.iter().map(display).collect::<Vec<_>>().join(", ")}
    else {v.to_string()}
}
fn list(v:&Value)->impl Iterator<Item=&Value> { v.as_array().into_iter().flatten() }
fn s(v:&Value)->&str {v.as_str().unwrap_or_default()}
fn owned(v:&Value)->String {s(v).to_owned()}
fn number(v:&Value)->Option<f32> {v.as_f64().map(|v|v as f32).filter(|v|v.is_finite())}
fn flag(v:&Value)->bool {v.as_bool().unwrap_or(false)}
fn rgb(v:&Value)->Option<Color32> {Some(Color32::from_rgb((number(&v[0])?*255.0)as u8,(number(&v[1])?*255.0)as u8,(number(&v[2])?*255.0)as u8))}
