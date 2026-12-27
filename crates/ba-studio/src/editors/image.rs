use crate::canvas::{Canvas, Spatial, VIEW_POINT, View, point, script, xy};
use crate::canvas::regions::{self, Regions};
use crate::client::OpContext;
use crate::editor::{Cx, Editor, Space};
use egui::{Align, Align2, Color32, ColorImage, FontId, Key, Pos2, PointerButton, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2};
use glam::{Vec2 as UvVec, Vec3};
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::LazyLock;
use std::time::Duration;

static READ: LazyLock<String> = LazyLock::new(|| script(r#"
const im=s.image, uv=s.uv_editor??s, overlay=s.overlay??s, ts=C.tool_settings, mask=s.mask;
const bf=ts.image_paint?.brush, unified=ts.unified_paint_settings??ts.image_paint?.unified_paint_settings;
const isUV=s.mode==='UV'||params.uv;
function snapshot(o) {
    const m=o.data, l=m.uv_layers?.active;
    if(!l)return null;
    const p=m.polygons, v=m.vertices, c=m.loops;
    const col=(list,field,buf)=>{list.foreach_get(field,buf);return buf;};
    const attr=(name,len)=>{
        const buf=new Int32Array(len), data=m.attributes.get(name)?.data;
        return data?col(data,'value',buf):buf;
    };
    const uvData=m.attributes.get(l.name)?.data;
    if(!uvData)return null;
    const coords=col(uvData,'vector',new Float32Array(c.length*2));
    const xyz=uv.show_stretch?col(v,'co',new Float32Array(v.length*3)):[];
    const vert=(uv.show_stretch||ts.use_uv_select_sync)?col(c,'vertex_index',new Int32Array(c.length)):[];
    const offset=col(p,'loop_start',new Int32Array(p.length));
    const lengths=col(p,'loop_total',new Int32Array(p.length));
    const hidden=col(p,'hide',new Int32Array(p.length)), selected=col(p,'select',new Int32Array(p.length));
    const sync=ts.use_uv_select_sync, flags=new Uint8Array(p.length);
    let vsel, edge;
    if(sync){
        const verts=col(v,'select',new Int32Array(v.length)), edges=col(m.edges,'select',new Int32Array(m.edges.length));
        const indices=col(c,'edge_index',new Int32Array(c.length));
        vsel=vert.map(i=>verts[i]);edge=indices.map(i=>edges[i]);
    }else{
        vsel=attr('.uv_select_vert',c.length);
        edge=attr('.uv_select_edge',c.length);
    }
    const pinned=attr('.pn.'+l.name,c.length);
    const face=sync?selected:attr('.uv_select_face',p.length);
    for(let f=0;f<p.length;f++)if(!hidden[f]&&(sync||selected[f]))flags[f]=1+2*face[f];
    return [coords,xyz,vert,offset,lengths,flags,vsel,edge,pinned].map(x=>Array.from(x));
}
return {sidebar:s.show_region_ui, toolbar:s.show_region_toolbar, shelf:s.show_region_asset_shelf,
    navigation:s.show_gizmo!==false&&s.show_gizmo_navigate!==false,
    zoom_to_mouse:read(()=>C.preferences.inputs.use_zoom_to_mouse),
    tool:read(()=>C.workspace?.tools.from_space_image_mode(isUV?'UV':s.mode)?.idname),
    view:read(()=>s.studio_view_transform()), image:im?.name,
    size:read(()=>vec(im.size)),aspect:vec(im?.display_aspect),slot:read(()=>im.render_slots.active_index),
    image_frame:read(()=>s.image_user.frame_current),
    tiles:im?.source==='TILED'?read(()=>im.tiles.values().map(x=>[x.number,x.label])):null,tile:read(()=>im.tiles.active_index),
    display:read(()=>s.studio_display(C.window)),mode:s.mode,overlays:overlay.show_overlays,face:uv.show_faces,
    grid:overlay.show_grid_background!==false,grid_over_image:uv.show_grid_over_image,
    grid_shape:vec(uv.tile_grid_shape),grid_source:uv.grid_shape_source,grid_subdiv:vec(uv.custom_grid_subdivisions),
    stretch:uv.show_stretch,stretch_type:uv.display_stretch_type,stretch_opacity:uv.stretch_opacity,
    cursor:vec(s.cursor_location), pivot:s.pivot_point, sample:read(()=>s.sample_overlay), uv_mode:ts.uv_select_mode,
    brush:bf?.name,
    brush_size:unified?.use_unified_size?unified.size:bf?.size,
    brush_color:vec(unified?.use_unified_color?unified.color:bf?.color),
    brush_strength:unified?.use_unified_strength?unified.strength:bf?.strength,
    masks:bpy.data.masks.keys(), mask:mask?.name, splines:read(()=>mask.layers.values().filter(l=>!l.hide).flatMap(l=>l.splines.values().map(s=>
       [s.use_cyclic,s.points.values().map(p=>[vec(p.co),vec(p.handle_left),vec(p.handle_right),p.select_control_point,p.select_left_handle,p.select_right_handle])]))),
    uv:isUV?C.objects_in_mode_unique_data.filter(o=>o.type==='MESH'&&o.mode==='EDIT').map(snapshot).filter(Boolean):[]};
"#));


static SELECT_REGION: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{VIEW_POINT}
s.studio_view_transform(params.mapping);
const path=params.path.map(view), mode=params.mode, radius=25;
const first=path[0],last=path.at(-1);
const [x,y]=first,[ex,ey]=last;
const bounds={{xmin:Math.floor(Math.min(x,ex)),xmax:Math.ceil(Math.max(x,ex)),
    ymin:Math.floor(Math.min(y,ey)),ymax:Math.ceil(Math.max(y,ey))}};
if(!params.mask){{
    if(params.kind==='BOX')return op('uv.select_box',{{...bounds,mode,wait_for_input:false}});
    if(params.kind==='LASSO')return op('uv.select_lasso',{{mode,path:path.map(loc=>({{loc}}))}});
    let status=['CANCELLED'];
    for(const [i,[x,y]] of path.entries()) {{
        const next=op('uv.select_circle',{{x:Math.floor(x),y:Math.floor(y),radius,mode:i&&mode==='SET'?'ADD':mode,wait_for_input:false}});
        if(next.includes('FINISHED'))status=next;
    }}
    return status;
}}
const mask=s.mask;
if(!mask||mask.name!==params.mask)return ['CANCELLED'];
function hit([px,py]) {{
    if(params.kind==='BOX')return px>=bounds.xmin&&px<=bounds.xmax&&py>=bounds.ymin&&py<=bounds.ymax;
    if(params.kind==='CIRCLE')return path.some(([x,y])=>(px-x)**2+(py-y)**2<=radius*radius);
    let inside=false;
    for(let i=0,j=path.length-1;i<path.length;j=i++){{
        const [ax,ay]=path[j],[bx,by]=path[i];
        if((ay>py)!==(by>py)&&px<(bx-ax)*(py-ay)/(by-ay)+ax)inside=!inside;
    }}
    return inside;
}}
let changed=false;
if(mode==='SET')op('mask.select_all',{{action:'DESELECT'}},{{mask}});
for(const layer of mask.layers.values()){{
    if(layer.hide||layer.hide_select)continue;
    for(const spline of layer.splines.values())for(const p of spline.points.values()){{
        let [u,v]=vec(p.co);
        if(params.aspect>=1)v=(v-0.5)*params.aspect+0.5;
        else u=(u-0.5)/params.aspect+0.5;
        if(!hit(view([u,v])))continue;
        const select=mode!=='SUB';
        if(params.kind==='LASSO'&&select&&p.select_control_point)continue;
        p.select_control_point=select;
        p.select_left_handle=select;
        p.select_right_handle=select;
        changed=true;
    }}
}}
return [changed||mode==='SET'?'FINISHED':'CANCELLED'];
"#)));
static MASK_PICK: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{VIEW_POINT}
s.studio_view_transform(params.mapping);
const p=view(params.uv);
return op('mask.select',{{location:params.at,extend:params.extend,deselect_all:!params.extend}},
    {{mask:s.mask,event:{{mouse_region_x:p[0],mouse_region_y:p[1]}}}});
"#)));
static MASK_DRAG: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{VIEW_POINT}
s.studio_view_transform(params.mapping);
const [x,y]=view(params.from), [ex,ey]=view(params.to);
const context={{area:a,region:r,space_data:s,mask:s.mask,
    event:{{mouse_region_x:x,mouse_region_y:y,end_mouse_region_x:ex,end_mouse_region_y:ey}}}};
return C.temp_override(context,()=>!params.add?bpy.ops.mask.slide_point('INVOKE_DEFAULT',{{}}):
    params.feather?bpy.ops.mask.add_feather_vertex_slide('INVOKE_DEFAULT',{{MASK_OT_add_feather_vertex:{{location:params.at}}}}):
    bpy.ops.mask.add_vertex_slide('INVOKE_DEFAULT',{{MASK_OT_add_vertex:{{location:params.at}}}}));
"#)));
static PAINT: LazyLock<String> = LazyLock::new(|| script(r#"
if(s.image?.name!==params.image)throw Error('The paint image changed');
s.studio_view_transform(params.mapping);
return C.temp_override({area:a,region:r,space_data:s,event:{path:params.path}},
    ()=>bpy.ops.paint.image_paint('INVOKE_DEFAULT',{}));
"#));
static NAVIGATE: LazyLock<String> = LazyLock::new(|| script(r#"
return s.studio_view_transform(params.mapping);
"#));
static BRUSH_ASSETS: LazyLock<String> = LazyLock::new(|| script("return s.studio_brush_assets();"));
static RASTER: LazyLock<String> = LazyLock::new(|| script(r#"
const view=params.backdrop?{offset:vec(s.backdrop_offset),zoom:s.backdrop_zoom}:null;
const envelope={view,serial:params.serial,tile:params.tile};
try {
    const im=params.backdrop?s.studio_viewer_image():s.image;
    if(!im)return envelope;
    return {...envelope,image:im.studio_read_texture({
        tile:im.source==='TILED'?params.tile:null,
        frame:params.backdrop?null:s.image_user?.frame_current,
        channels:params.backdrop?(s.backdrop_channels||'COLOR'):params.channels,
        max_texture:params.max_texture,
        space:params.backdrop?null:s,
        window:C.window,repeat:params.repeat,previous:params.previous
    })};
} catch(e) {return {...envelope,error:String(e)};}
"#));
static SCOPES: LazyLock<String> = LazyLock::new(|| script(r#"
return {serial:params.serial,scopes:s.studio_scopes(),line:s.studio_sample_line()};
"#));
static SAMPLE_LINE: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{VIEW_POINT}
s.studio_view_transform(params.mapping);
const [xstart,ystart]=view(params.from),[xend,yend]=view(params.to);
return op('image.sample_line',{{xstart,ystart,xend,yend}});
"#)));
static SAMPLE: LazyLock<String> = LazyLock::new(|| script(&format!(r#"{VIEW_POINT}
s.studio_view_transform(params.mapping);
const [x,y]=view(params.uv);
const status=C.temp_override({{area:a,region:r,space_data:s,event:{{mouse_region_x:x,mouse_region_y:y}}}},()=>
    bpy.ops.image.sample('INVOKE_DEFAULT',{{size:params.size}}));
return {{status:[...status],sample:s.sample_overlay}};
"#)));

#[derive(Clone, Copy)]
enum Transform { Move, Rotate, Scale }
enum UvPivot { Bounds, Cursor, Median }
#[derive(Clone, Copy)]
struct Pose { tool: Transform, center: Pos2, from: Pos2, to: Pos2, pixel_size:f32 }
impl Pose {
    fn angle(self) -> f32 {
        let a = self.from-self.center; let b = self.to-self.center;
        (a.x*b.y-a.y*b.x).atan2(a.dot(b))
    }
    fn factor(self) -> f32 {
        let from=self.from-self.center;
        let to=self.to-self.center;
        let length=from.length();
        let base=if length==0.0{self.pixel_size}else{length};
        let ratio=to.length()/base;
        if from.dot(to)<0.0{-ratio}else{ratio}
    }
    fn offset(self) -> Vec2 { self.to-self.from }
    fn apply(self, p: Pos2) -> Pos2 {
        match self.tool {
            Transform::Move => p+self.offset(),
            Transform::Rotate => {
                let d=p-self.center;let (sin,cos)=self.angle().sin_cos();
                self.center+vec2(cos*d.x-sin*d.y,sin*d.x+cos*d.y)
            }
            Transform::Scale => self.center+(p-self.center)*self.factor(),
        }
    }
}

#[derive(Clone, Copy)]
struct Corner { uv: Pos2, selected: bool, edge: bool, pinned: bool, angle: f32 }
struct Face { range: Range<usize>, selected: bool, uv_area: f32, area: f32, bounds: Rect, tris: Range<usize> }
#[derive(Default)]
struct Uvs {
    corners: Vec<Corner>, faces: Vec<Face>, triangles: Vec<[usize;3]>, index: Spatial,
    center: Option<Pos2>, selected_bounds: Option<Rect>, ratio: f32,
}
impl Uvs {
    fn update(&mut self, data:&Value, aspect:f32, calculate:bool) {
        self.corners.clear(); self.faces.clear(); self.triangles.clear();
        self.center=None;self.selected_bounds=None;
        let mut area=0.0;let mut uv_area=0.0;
        let mut center=Vec2::ZERO;let mut count=0;
        for mesh in list(data) {
            let loops=arr(&mesh[0]);let points=arr(&mesh[1]);let vert=arr(&mesh[2]);
            let start=arr(&mesh[3]);let sizes=arr(&mesh[4]);let flags=arr(&mesh[5]);
            let selected=arr(&mesh[6]);let edges=arr(&mesh[7]);let pinned=arr(&mesh[8]);
            let pos=|i:usize|pos2(float(loops.get(i*2))*aspect,float(loops.get(i*2+1)));
            let xyz=|i:usize|{let v=index(vert.get(i))*3;Vec3::new(float(points.get(v)),float(points.get(v+1)),float(points.get(v+2)))};
            for (i,f) in flags.iter().enumerate() {
                let f=f.as_u64().unwrap_or_default();
                if f&1==0 { continue; }
                let a=index(start.get(i));let n=index(sizes.get(i));
                if n<3||a.checked_add(n).is_none_or(|end|end>loops.len()/2){continue;}
                let begin=self.corners.len();
                let mut bounds=Rect::NOTHING;let mut uv_total=0.0;let mut normal=Vec3::ZERO;
                let origin=pos(a);let origin_3d=if calculate {xyz(a)} else {Vec3::ZERO};
                for j in 0..n {
                    let k=a+j;let p=pos(k);let prev=a+(j+n-1)%n;let next=a+(j+1)%n;
                    let mut angle=0.0;
                    if calculate {
                        let p3=xyz(k);let n3=xyz(next);let l3=xyz(prev);
                        let u=pos(next)-p;let v=pos(prev)-p;
                        let ua=UvVec::new(u.x,u.y).angle_to(UvVec::new(v.x,v.y)).abs();
                        let fa=(n3-p3).angle_between(l3-p3);
                        if ua.is_finite()&&fa.is_finite() {let a=1.0-(ua-fa).abs()/std::f32::consts::PI;angle=1.0-a*a;}
                        let u=p-origin;let v=pos(next)-origin;uv_total+=u.x*v.y-u.y*v.x;
                        normal+=(p3-origin_3d).cross(n3-origin_3d);
                    }
                    bounds=bounds.union(Rect::from_min_max(p,p));
                    let selected=bit(selected.get(k));
                    if selected || f&2!=0 {
                        center+=p.to_vec2();count+=1;
                        self.selected_bounds=Some(self.selected_bounds.unwrap_or(Rect::NOTHING).union(Rect::from_min_max(p,p)));
                    }
                    self.corners.push(Corner {uv:p,selected,edge:bit(edges.get(k)),pinned:bit(pinned.get(k)),angle});
                }
                let tri_begin=self.triangles.len();
                triangulate(&self.corners[begin..],begin,&mut self.triangles);
                let area3=normal.length()*0.5;let area2=uv_total.abs()*0.5;
                area+=area3;uv_area+=area2;
                self.faces.push(Face {range:begin..begin+n,selected:f&2!=0,uv_area:area2,area:area3,bounds,tris:tri_begin..self.triangles.len()});
            }
        }
        if count>0 { self.center=Some(Pos2::ZERO+center/count as f32); }
        self.ratio=if area>0.0 {uv_area/area}else{0.0};
        self.index.rebuild(self.faces.iter().map(|f|f.bounds));
    }

    fn draw(&self, c:&Canvas, pose:Option<Pose>, stretch:Option<&str>, fill:bool, opacity:f32, mode:&str) {
        let visible=c.visible();
        let query=if let Some(p)=pose { visible.union(visible.translate(-p.offset())).union(self.selected_bounds.unwrap_or(Rect::NOTHING)) } else {visible};
        self.index.visit(query,|i| {
            let face=&self.faces[i];
            let corners=&self.corners[face.range.clone()];
            let at=|j:usize|{
                let row=self.corners[j];
                c.screen(if let Some(p)=pose.filter(|_|row.selected||face.selected) {p.apply(row.uv)} else {row.uv})
            };
            let selected=Color32::from_rgb(255,133,0);
            let edge=Color32::from_gray(192);
            if stretch.is_some() || fill {
                let ratio=(face.area/face.uv_area)*self.ratio;
                let stretch_area=if ratio.is_finite()&&ratio>0.0 {1.0-ratio.min(ratio.recip())} else {1.0};
                let ink=|i:usize|match stretch {
                    Some("ANGLE")=>heat(self.corners[i].angle,opacity),
                    Some(_)=>heat(stretch_area,opacity),
                    None if face.selected=>Color32::from_rgba_unmultiplied(255,133,0,60),
                    None=>Color32::from_white_alpha(10),
                };
                let mut mesh=egui::Mesh::default();
                for &[a,b,d] in &self.triangles[face.tris.clone()] {
                    let j=mesh.vertices.len() as u32;
                    for index in [a,b,d] {mesh.colored_vertex(at(index),ink(index));}
                    mesh.add_triangle(j,j+1,j+2);
                }
                c.painter.add(egui::Shape::mesh(mesh));
            }
            for (j, corner) in corners.iter().enumerate() {
                let first=face.range.start+j;let second=face.range.start+(j+1)%corners.len();
                let p=at(first);
                let ink=if corner.edge || face.selected {selected}else{edge};
                c.painter.line_segment([p,at(second)],Stroke::new(2.0,Color32::BLACK));
                c.painter.line_segment([p,at(second)],Stroke::new(1.0,ink));
                if mode=="VERTEX" || corner.pinned {
                    c.painter.circle_filled(p,if corner.pinned {3.0}else{1.5},if corner.pinned {Color32::from_rgb(231,75,86)}
                        else if corner.selected {selected}else{edge});
                }
            }
        });
    }
}

fn triangulate(corners:&[Corner],first:usize,out:&mut Vec<[usize;3]>) {
    let n=corners.len();
    let cross=|a:Pos2,b:Pos2,p:Pos2|{let d=b-a;let q=p-a;d.x*q.y-d.y*q.x};
    let signed=(1..n-1).map(|i|cross(corners[0].uv,corners[i].uv,corners[i+1].uv)).sum::<f32>().signum();
    if (0..n).all(|i|(signed*cross(corners[(i+n-1)%n].uv,corners[i].uv,corners[(i+1)%n].uv))>=0.0) {
        out.extend((1..n-1).map(|i|[first,first+i,first+i+1]));return;
    }
    let mut rest:Vec<_>=(0..n).collect();
    while rest.len()>2 {
        let len=rest.len();
        let Some((i,tri))=(0..len).find_map(|i| {
            let ids=[rest[(i+len-1)%len],rest[i],rest[(i+1)%len]];
            let [a,b,c]=ids.map(|j|corners[j].uv);
            (signed*cross(a,b,c)>0.0&&!rest.iter().any(|j| {
                let p=corners[*j].uv;!ids.contains(j)&&[cross(a,b,p),cross(b,c,p),cross(c,a,p)].into_iter().all(|v|signed*v>0.0)
            })).then_some((i,ids.map(|j|j+first)))
        }) else { break; };
        out.push(tri);rest.remove(i);
    }
}

struct MaskPoint { co:Pos2, left:Pos2, right:Pos2, selected:bool, sl:bool, sr:bool }
struct Spline { points:Vec<MaskPoint>, closed:bool }
struct StrokePoint { uv:Pos2, mouse:Pos2, time:f64, pressure:f32 }
struct StrokeDraw { points:Vec<StrokePoint>, color:Color32 }
struct BoxDrag { from:Pos2, to:Pos2 }
struct RegionSelect { kind:&'static str, mode:&'static str, path:Vec<Pos2> }
enum Frame { All { fit:bool }, Selected }

#[derive(Default)]
struct ImageGrid {
    enabled:bool,
    over_image:bool,
    shape:Vec2,
    step:Option<Vec2>,
    pixels:bool,
}

impl ImageGrid {
    fn read(value:&Value)->Self {
        Self {
            enabled:value["grid"].as_bool().unwrap_or(true),
            over_image:bit(Some(&value["grid_over_image"])),
            shape:point(&value["grid_shape"]).unwrap_or(pos2(1.0,1.0)).to_vec2().max(Vec2::splat(1.0)),
            step:(value["grid_source"]=="FIXED").then(||{
                let subdivisions=point(&value["grid_subdiv"]).unwrap_or(pos2(10.,10.));
                vec2(subdivisions.x.max(1.).recip(),subdivisions.y.max(1.).recip())
            }),
            pixels:value["grid_source"]=="PIXEL",
        }
    }

    fn draw(&self,canvas:&Canvas,aspect:f32,size:Vec2,background:bool) {
        if !self.enabled {return;}
        let zoom=canvas.view.zoom;
        let extent=vec2(self.shape.x*aspect,self.shape.y);
        let bounds=Rect::from_min_max(Pos2::ZERO,extent.to_pos2());
        let visible=canvas.visible().intersect(bounds);
        if !visible.is_positive(){return;}
        let rect=canvas.rect(bounds);
        if background {canvas.painter.rect_filled(rect,0.,Color32::from_gray(56));}
        // Blender's dynamic UV grid uses powers of eight and a View2D distance of 16 pixels.
        let metric=vec2(aspect,1.0);
        let distance=(8./zoom)*(aspect.recip()+1.);
        let dynamic=8.0_f32.powf(distance.log(8.0).ceil());
        let step=if self.pixels {vec2(size.x.recip(),size.y.recip())}
            else {self.step.unwrap_or(Vec2::splat(dynamic))}*metric;
        let ranges=[(visible.left(),visible.right(),step.x),(visible.top(),visible.bottom(),step.y)];
        for (axis,(from,to,gap)) in ranges.into_iter().enumerate() {
            let opacity=((gap*zoom-2.)/2.).clamp(0.,1.);
            if opacity==0. {continue;}
            let stroke=Stroke::new(1.,Color32::from_gray(70).gamma_multiply(opacity));
            for i in (from/gap).ceil() as i32..=(to/gap).floor() as i32 {
                let p=i as f32*gap;
                if axis==0 {
                    canvas.painter.line_segment([canvas.screen(pos2(p,visible.top())),canvas.screen(pos2(p,visible.bottom()))],stroke);
                } else {
                    canvas.painter.line_segment([canvas.screen(pos2(visible.left(),p)),canvas.screen(pos2(visible.right(),p))],stroke);
                }
            }
        }
        let stroke=Stroke::new(1.,Color32::from_gray(108));
        for x in visible.left().div_euclid(aspect) as i32..=(visible.right()/aspect).ceil() as i32 {
            let x=x as f32*aspect;
            if x>=0.0&&x<=extent.x {
                canvas.painter.line_segment([canvas.screen(pos2(x,visible.top())),canvas.screen(pos2(x,visible.bottom()))],stroke);
            }
        }
        for y in visible.top().floor() as i32..=visible.bottom().ceil() as i32 {
            let y=y as f32;
            if y>=0.0&&y<=extent.y {
                canvas.painter.line_segment([canvas.screen(pos2(visible.left(),y)),canvas.screen(pos2(visible.right(),y))],stroke);
            }
        }
    }
}

struct BrushAsset { name:String, category:String, path:String, icon:Option<TextureHandle> }

#[derive(Default)]
struct BrushShelf {
    assets:Vec<BrushAsset>, error:Option<String>, loaded:bool, category:String, search:String,
}

impl BrushShelf {
    fn show(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,rect:Rect,active:&str) {
        if !self.loaded {
            let key=format!("image-brush-assets:{}",cx.area);
            if let Some(answer)=cx.client.query(&key,&BRUSH_ASSETS,json!({"area":cx.area})){
                self.loaded=true;
                match answer {
                    Ok(data)=>self.assets=list(data).map(|row|{
                        let name=owned(&row[0]);
                        let icon=(||{
                            let w=usize::try_from(row[3][0].as_u64()?).ok()?;
                            let h=usize::try_from(row[3][1].as_u64()?).ok()?;
                            let pixels=base64(row[3][2].as_str()?,w.checked_mul(h)?.checked_mul(4)?)?;
                            Some(ui.ctx().load_texture(&name,ColorImage::from_rgba_unmultiplied([w,h],&pixels),TextureOptions::LINEAR))
                        })();
                        BrushAsset{name,category:owned(&row[1]),path:owned(&row[2]),icon}
                    }).collect(),
                    Err(error)=>self.error=Some(error.clone()),
                }
            }
        }
        let header=Rect::from_min_size(rect.min,vec2(rect.width(),24.0));
        let items=Rect::from_min_max(pos2(rect.left(),header.bottom()),rect.max);
        cx.register_region("ASSET_SHELF_HEADER",header);
        cx.register_region("ASSET_SHELF",items);
        let mut bar=regions::overlay(ui,header,"image-brush-shelf-header",1.0);
        bar.painter().rect_filled(header,0.0,Color32::from_gray(39));
        bar.horizontal_centered(|ui|{
            ui.add_space(8.0);
            crate::layout_data::icons::label(ui,"ALIGN_JUSTIFY","");
            ui.add_space(6.0);
            for category in ["All","Basic","Erase","Pixel Art","Utilities"] {
                let value=if category=="All"{""}else{category};
                if ui.selectable_label(self.category==value,category).clicked(){self.category=value.into();}
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center),|ui|{
                ui.add_space(4.0);
                ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search").desired_width(152.0));
            });
        });
        let mut shelf=regions::overlay(ui,items,"image-brush-shelf",1.0);
        shelf.painter().rect_filled(items,0.0,Color32::from_gray(48));
        if !self.loaded {shelf.spinner();return;}
        if let Some(error)=&self.error {shelf.colored_label(shelf.visuals().error_fg_color,error);return;}
        let term=self.search.to_ascii_lowercase();
        egui::ScrollArea::horizontal().id_salt("image-brush-assets").show(&mut shelf,|ui|{
            ui.spacing_mut().item_spacing.x=3.0;
            ui.horizontal(|ui|{
                for brush in &self.assets {
                    if !self.category.is_empty()&&brush.category!=self.category {continue;}
                    if !term.is_empty()&&!brush.name.to_ascii_lowercase().contains(&term){continue;}
                    let (rect,response)=ui.allocate_exact_size(vec2(54.0,54.0),Sense::click());
                    let selected=active==brush.name;
                    let paint=ui.painter();
                    if selected||response.hovered() {
                        paint.rect_filled(rect,2.0,if selected{Color32::from_rgb(66,104,157)}else{Color32::from_gray(65)});
                    }
                    if let Some(icon)=&brush.icon {
                        paint.image(icon.id(),rect.shrink(2.0),Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),Color32::WHITE);
                    } else if let Some(icon)=crate::layout_data::icons::image(ui,"BRUSH_DATA") {
                        let bounds=rect.shrink(18.0);
                        ui.put(bounds,icon.fit_to_exact_size(bounds.size()));
                    }
                    if response.on_hover_text(&brush.name).clicked(){
                        op(cx,"brush.asset_activate",json!({"asset_library_type":"ESSENTIALS","relative_asset_identifier":brush.path}));
                    }
                }
            });
        });
    }
}

pub struct Image {
    space: Space,
    view: View,
    view_changed_at:Option<f64>,
    frame: Option<Frame>,
    pixels: Pixels,
    snapshot: Option<u64>,
    error: Option<String>,
    stamp_key: String,
    report_cursor: usize,
    name: String,
    mode: String,
    channels: String,
    display: ImageDisplay,
    aspect: f32,
    dimensions: Vec2,
    cursor: Pos2,
    overlays: bool,
    grid: ImageGrid,
    faces: bool,
    stretch: bool,
    stretch_type: String,
    stretch_opacity: f32,
    uv_mode: String,
    uv_pivot: UvPivot,
    uv: Uvs,
    render_slot: usize,
    image_frame: Option<i64>,
    tiles: Vec<(u32,String)>,
    tile: usize,
    /// The next drag draws the sample line, after `image.sample_line`.
    line_armed: bool,
    /// `SpaceImageEditor.show_region_ui`.
    sidebar: bool,
    sidebar_category:String,
    toolbar:bool,
    tool:String,
    shelf_visible:bool,
    shelf:BrushShelf,
    active_brush:String,
    navigation:bool,
    zoom_to_mouse:bool,
    navigation_start:Option<View>,
    viewport:Rect,
    restore_view:Option<[f32;3]>,
    sample_size: u32,
    sample: Option<ImageSample>,
    line_drag:Option<BoxDrag>,
    sample_line:Option<BoxDrag>,
    brush_size: f32,
    brush_strength: f32,
    brush_color: [f32;3],
    mask: String,
    splines: Vec<Spline>,
    transform: Option<(Pose,bool)>,
    paint: Option<StrokeDraw>,
    select_drag: Option<RegionSelect>,
    mask_drag: Option<BoxDrag>,
    /// The mask drag in progress adds a point (`Some(true)` a feather point) and slides it.
    mask_add: Option<bool>,
    /// The Add Point toggle: a plain click then adds a mask point as Ctrl+click does.
    add_point: bool,
}
impl Image {
    pub fn new(space: Space) -> Self {
        Self {space,view:View::default(),view_changed_at:None,frame:None,pixels:Default::default(),
            snapshot:None,error:None,stamp_key:String::new(),report_cursor:0,name:String::new(),
            mode:if space==Space::Uv {"UV".into()} else {"VIEW".into()},channels:"COLOR_ALPHA".into(),display:Default::default(),aspect:1.0,dimensions:Vec2::splat(256.0),
            cursor:Pos2::new(0.5,0.5),overlays:true,grid:Default::default(),faces:true,stretch:false,stretch_type:"ANGLE".into(),stretch_opacity:0.65,
            uv_mode:"VERTEX".into(),uv_pivot:UvPivot::Bounds,uv:Default::default(),render_slot:0,image_frame:None,tiles:Vec::new(),tile:0,
            line_armed:false,sidebar:false,sidebar_category:String::new(),toolbar:false,tool:String::new(),
            shelf_visible:false,shelf:Default::default(),
            active_brush:String::new(),navigation:false,zoom_to_mouse:false,navigation_start:None,
            viewport:Rect::NOTHING,restore_view:None,sample_size:1,sample:None,brush_size:1.0,
            brush_strength:1.0,brush_color:[1.0;3],mask:String::new(),splines:Vec::new(),
            line_drag:None,sample_line:None,transform:None,paint:None,select_drag:None,mask_drag:None,mask_add:None,add_point:false }
    }

    fn sync(&mut self,cx:&mut Cx<'_>) {
        let sample_tag=format!("Image sample: {}",cx.area);
        let mut sampled=false;
        let reports=&cx.client.reports;
        for (label,res) in &reports[self.report_cursor.min(reports.len())..] {
            if label==&sample_tag {
                match res {
                    Ok(data)=>{self.sample=ImageSample::from(&data["sample"]);sampled=true;}
                    Err(err)=>self.error=Some(err.clone()),
                }
            } else if (label.starts_with("image.")&&!label.starts_with("image.view_")&&!label.starts_with("image.sample"))
                ||label=="paint.image_paint"||label.starts_with("render.") {
                self.pixels.refresh=true;
                if let Err(error)=res { self.error=Some(error.clone()); }
            }
        }
        self.report_cursor=reports.len();
        let key=format!("studio-image:{}",cx.area);
        if sampled {cx.client.invalidate(&key);}
        match cx.client.query_serial(&key,&READ,json!({"area":cx.area,"uv":self.space==Space::Uv})) {
            Some((serial,Ok(v))) if Some(serial)!=self.snapshot=>{
                let image_changed=self.snapshot.is_none()||self.name!=s(&v["image"]);
                self.snapshot=Some(serial);
                if image_changed {
                    self.pixels.images.clear();self.pixels.refresh=true;self.error=None;self.sample_line=None;
                    self.restore_view=Some([v["view"][0].as_f64().filter(|v|*v>0.0).unwrap_or(1.0) as f32,
                        float(v["view"].get(1)),float(v["view"].get(2))]);
                }
                self.name=owned(&v["image"]);
                self.sidebar=bit(v.get("sidebar"));
                self.toolbar=bit(v.get("toolbar"));
                self.navigation=bit(v.get("navigation"));
                self.zoom_to_mouse=bit(v.get("zoom_to_mouse"));
                self.shelf_visible=bit(v.get("shelf"));
                self.active_brush=owned(&v["brush"]);
                self.mode=v["mode"].as_str().unwrap_or(if self.space==Space::Uv{"UV"}else{"VIEW"}).to_owned();
                if self.space==Space::Uv && self.mode=="VIEW" { self.mode="UV".into(); }
                self.tool=v["tool"].as_str().unwrap_or(match self.mode.as_str(){
                    "PAINT"=>"builtin.brush","VIEW"=>"builtin.sample",_=>"builtin.select_box",
                }).to_owned();
                self.channels=v["display"]["channel"].as_str().unwrap_or("COLOR").to_owned();
                self.display=ImageDisplay::from(&v["display"]);
                let size=point(&v["size"]).filter(|p|p.x>0.0&&p.y>0.0).unwrap_or(pos2(256.0,256.0));
                let asp=point(&v["aspect"]).filter(|p|p.x>0.0&&p.y>0.0).unwrap_or(pos2(1.0,1.0));
                self.dimensions=vec2(size.x,size.y*asp.y/asp.x);self.aspect=self.dimensions.x/self.dimensions.y;
                self.cursor=point(&v["cursor"]).unwrap_or(self.cursor);
                self.sample=ImageSample::from(&v["sample"]);
                self.overlays=v["overlays"].as_bool().unwrap_or(true);self.faces=v["face"].as_bool().unwrap_or(true);
                self.grid=ImageGrid::read(v);
                self.stretch=bit(Some(&v["stretch"]));self.stretch_type=v["stretch_type"].as_str().unwrap_or("ANGLE").to_owned();
                self.stretch_opacity=v["stretch_opacity"].as_f64().unwrap_or(0.65) as f32;
                self.uv_mode=v["uv_mode"].as_str().unwrap_or("VERTEX").to_owned();
                self.uv_pivot=match s(&v["pivot"]) {
                    "CURSOR"=>UvPivot::Cursor,
                    "MEDIAN_POINT"|"INDIVIDUAL_ORIGINS"=>UvPivot::Median,
                    _=>UvPivot::Bounds,
                };
                self.uv.update(&v["uv"],self.aspect,self.stretch);
                self.render_slot=index(Some(&v["slot"]));
                self.image_frame=v["image_frame"].as_i64();
                self.tiles=list(&v["tiles"]).filter_map(|v|Some((u32::try_from(v[0].as_u64()?).ok()?,owned(&v[1])))).collect();
                let tile=index(Some(&v["tile"]));
                self.tile=tile;
                self.brush_size=v["brush_size"].as_f64().unwrap_or(1.0) as f32;
                self.brush_strength=v["brush_strength"].as_f64().unwrap_or(1.0) as f32;
                self.brush_color=std::array::from_fn(|i|float(v["brush_color"].get(i)));
                self.mask=owned(&v["mask"]);
                let aspect=self.aspect;
                let point_in_mask=|v:&Value|point(v).map(|p| project(mask_to_image(p,aspect),aspect));
                self.splines=list(&v["splines"]).map(|a|Spline { closed:bit(Some(&a[0])),points:list(&a[1]).filter_map(|p|Some(MaskPoint {
                    co:point_in_mask(&p[0])?,left:point_in_mask(&p[1])?,right:point_in_mask(&p[2])?,selected:bit(p.get(3)),sl:bit(p.get(4)),sr:bit(p.get(5)) })).collect() }).collect();
            }
            Some((_,Err(e)))=>self.error=Some(e.clone()),
            _=>{}
        }
    }

    /// Slides the picked mask point from `from` to `to`; `add` inserts one there first.
    fn mask_edit(&self,cx:&mut Cx<'_>,from:Pos2,to:Pos2,add:Option<bool>) {
        let from=unproject(from,self.aspect);
        let label=match add {Some(true)=>"mask.add_feather_vertex_slide",Some(false)=>"mask.add_vertex_slide",None=>"mask.slide_point"};
        cx.client.edit(label,&MASK_DRAG,json!({"area":cx.area,"from":xy(from),"to":xy(unproject(to,self.aspect)),
            "at":xy(image_to_mask(from,self.aspect)),"add":add.is_some(),"feather":add==Some(true),"mapping":self.view_transform()}));
    }

    fn region_select(&self,cx:&mut Cx<'_>,gesture:RegionSelect) {
        if gesture.kind=="LASSO"&&gesture.path.len()<3||self.mode=="MASK"&&self.mask.is_empty(){return;}
        let prefix=if self.mode=="MASK"{"mask"}else{"uv"};
        let id=format!("{prefix}.select_{}",gesture.kind.to_ascii_lowercase());
        cx.client.edit(&id,&SELECT_REGION,json!({"area":cx.area,"kind":gesture.kind,"mode":gesture.mode,
            "path":gesture.path.into_iter().map(|p|xy(unproject(p,self.aspect))).collect::<Vec<_>>(),
            "mask":if self.mode=="MASK"{self.mask.as_str()}else{""},"aspect":self.aspect,"mapping":self.view_transform()}));
    }

    fn selection(&self,cx:&mut Cx<'_>,p:Pos2,extend:bool,sample:bool) {
        let uv=unproject(p,self.aspect);
        if self.mode=="MASK" {
            let at=image_to_mask(uv,self.aspect);
            if !self.mask.is_empty() { cx.client.edit("mask.select",&MASK_PICK,json!({"area":cx.area,
                "uv":xy(uv),"at":xy(at),"extend":extend,"mapping":self.view_transform()})); }
        } else if self.mode=="UV" {
            op(cx,"uv.select",json!({"location":xy(uv),"toggle":extend,"deselect_all":!extend}));
        } else if self.mode=="VIEW"&&sample&&!self.name.is_empty() {
            cx.client.edit(&format!("Image sample: {}",cx.area),&SAMPLE,json!({"area":cx.area,
                "uv":xy(uv),"size":self.sample_size,"mapping":self.view_transform()}));
        }
    }

    fn commit_transform(&self,cx:&mut Cx<'_>,pose:Pose) {
        if pose.from==pose.to { return; }
        match pose.tool {
            Transform::Move => {
                let d=pose.offset();op(cx,"transform.translate",json!({"value":[d.x/self.aspect,d.y,0.0]}));
            }
            // Blender's rotation operator takes the clockwise mouse angle.
            Transform::Rotate => op(cx,"transform.rotate",json!({"value":-pose.angle()})),
            Transform::Scale => {let f=pose.factor();op(cx,"transform.resize",json!({"value":[f,f,f]}));}
        }
    }

    fn stroke(&self, point:StrokePoint) -> StrokeDraw {
        let [r,g,b]=self.brush_color.map(|v|(v*255.0).round()as u8);
        let color=Color32::from_rgba_unmultiplied(r,g,b,(self.brush_strength*200.0)as u8);
        StrokeDraw {points:vec![point],color}
    }

    fn send_stroke(&mut self,cx:&mut Cx<'_>,stroke:StrokeDraw) {
        if stroke.points.is_empty(){return;}
        let t=stroke.points[0].time;
        let path:Vec<_>=stroke.points.into_iter()
            .map(|p|json!({"x":p.mouse.x,"y":p.mouse.y,"time":p.time-t,"pressure":p.pressure})).collect();
        cx.client.edit("paint.image_paint",&PAINT,json!({"area":cx.area,"image":self.name,"path":path,"mapping":self.view_transform()}));
    }

    fn input(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,c:&Canvas,before:View,blocked:&[Rect]) {
        let r=&c.response;
        let input=ui.input(|i| (i.time,i.pointer.interact_pos(),i.pointer.press_origin(),i.modifiers,
            i.key_pressed(Key::Escape),i.key_pressed(Key::Enter),
            i.key_pressed(Key::L),i.key_pressed(Key::A),i.key_pressed(Key::Delete)));
        let (time,mouse,start,mods,escape,enter,linked,select_all,delete)=input;
        let free=|p|!blocked.iter().any(|r|r.contains(p));
        let hover=r.hovered()&&mouse.is_some_and(free);
        if c.view.zoom!=before.zoom||c.view.center!=before.center {
            self.view_changed_at=Some(time);
        }
        if let Some(changed)=self.view_changed_at {
            if r.drag_stopped_by(PointerButton::Middle)||!r.dragged_by(PointerButton::Middle)&&time-changed>=0.12 {
                self.view_changed_at=None;
                self.save_view(cx);
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(130));
            }
        }
        if escape {self.transform=None;self.paint=None;self.select_drag=None;self.mask_drag=None;self.line_drag=None;return;}
        if hover&&!ui.ctx().egui_wants_keyboard_input() {
            if self.mode=="UV" {
                if select_all {op(cx,"uv.select_all",json!({"action":if mods.alt{"DESELECT"}else{"SELECT"}}));}
                if linked&&let Some(p)=mouse {op(cx,"uv.select_linked_pick",json!({"location":xy(unproject(c.world(p),self.aspect)),"extend":mods.shift}));}
            } else if self.mode=="MASK" {
                if delete&&!self.mask.is_empty(){op(cx,"mask.delete",json!({"confirm":false}));}
                if select_all&&!self.mask.is_empty(){op(cx,"mask.select_all",json!({"action":"SELECT"}));}
            }
        }
        if let Some((mut pose,drag))=self.transform {
            if let Some(p)=mouse {pose.to=c.world(p);}
            if !drag&&(enter||r.clicked())||drag&&r.drag_stopped_by(PointerButton::Primary) {
                self.commit_transform(cx,pose);self.transform=None;
            } else {self.transform=Some((pose,drag));}
            return;
        }
        let aspect=self.aspect;
        if self.mode=="PAINT"&&!self.name.is_empty()&&!self.tool.starts_with("builtin.annotate") {
            let absolute=|p:Pos2|pos2(p.x-r.rect.left(),r.rect.bottom()-p.y);
            let sample=|p:Pos2,pressure|StrokePoint {uv:unproject(c.world(p),aspect),mouse:absolute(p),time,pressure};
            let accepts_press=r.is_pointer_button_down_on()||r.clicked_by(PointerButton::Primary)
                ||r.drag_stopped_by(PointerButton::Primary);
            ui.input(|input|{
                for event in &input.events {
                    match event {
                        egui::Event::PointerButton{pos,button:PointerButton::Primary,pressed:true,..}
                            if accepts_press&&r.rect.contains(*pos)&&free(*pos)=>
                        {
                            self.paint=Some(self.stroke(sample(*pos,1.0)));
                        }
                        egui::Event::PointerMoved(pos)
                        |egui::Event::PointerButton{pos,button:PointerButton::Primary,pressed:false,..}
                            if let Some(stroke)=&mut self.paint =>
                        {
                            if stroke.points.last().is_none_or(|p|p.mouse!=absolute(*pos)) {
                                let pressure=stroke.points.last().map_or(1.0,|p|p.pressure);
                                stroke.points.push(sample(*pos,pressure));
                            }
                            if matches!(event,egui::Event::PointerButton{..}) {
                                let stroke=self.paint.take().unwrap();
                                self.send_stroke(cx,stroke);
                            }
                        }
                        egui::Event::Touch{pos,force:Some(force),..}
                            if let Some(p)=self.paint.as_mut().and_then(|s|s.points.last_mut())
                                &&p.mouse==absolute(*pos)=>
                        {
                            p.pressure=*force;
                        }
                        _=>{}
                    }
                }
            });
            return;
        }
        let select_mode=if mods.ctrl{"SUB"}else if mods.shift{"ADD"}else{"SET"};
        if !self.tool.starts_with("builtin.annotate")&&r.drag_started_by(PointerButton::Primary)
            &&let Some(p)=start.or(mouse).filter(|&p|free(p))
        {
            let p0=c.world(p);
            if self.mode=="VIEW"&&self.line_armed&&!self.name.is_empty() {
                self.line_drag=Some(BoxDrag{from:p0,to:p0});
            } else if self.mode=="UV"||self.mode=="MASK" {
                let gesture=match self.tool.as_str() {
                    "builtin.select_box"=>Some("BOX"),
                    "builtin.select_lasso"=>Some("LASSO"),
                    "builtin.select_circle"=>Some("CIRCLE"),
                    _=>None,
                };
                let transform=match self.tool.as_str() {
                    "builtin.move"|"builtin.transform"=>Some(Transform::Move),
                    "builtin.rotate"=>Some(Transform::Rotate),
                    "builtin.scale"=>Some(Transform::Scale),
                    _=>None,
                };
                let over_uv=self.mode=="UV"&&self.tool=="builtin.select"&&!mods.shift
                    &&self.uv.selected_bounds.is_some_and(|r|r.expand(6.0/c.view.zoom).contains(p0));
                if let Some(tool)=transform.or(over_uv.then_some(Transform::Move))
                    && let Some(center)=if self.mode=="UV"{self.uv_pivot_center()}else{self.mask_selection_center()}
                {
                    self.transform=Some((Pose{tool,center,from:p0,to:mouse.map_or(p0,|p|c.world(p)),pixel_size:1.0/c.view.zoom},true));
                } else if let Some(kind)=gesture && !self.add_point {
                    let mut path=vec![p0];
                    if kind=="BOX"{path.push(p0);}
                    self.select_drag=Some(RegionSelect{kind,mode:select_mode,path});
                } else if self.mode=="MASK"&&(mods.ctrl||self.add_point||!self.mask.is_empty()) {
                    self.mask_add=(mods.ctrl||self.add_point).then_some(mods.shift);
                    self.mask_drag=Some(BoxDrag{from:p0,to:p0});
                }
            }
        }
        if r.dragged_by(PointerButton::Primary)&&let Some(p)=mouse {
            if let Some(gesture)=&mut self.select_drag {
                let p=c.world(p);
                let last=gesture.path.last_mut().unwrap();
                if gesture.kind=="BOX" {*last=p;}
                else if last.distance(p)*c.view.zoom>=if gesture.kind=="CIRCLE"{12.5}else{1.0} {
                    gesture.path.push(p);
                }
            }
            if let Some(b)=&mut self.mask_drag {b.to=c.world(p);}
            if let Some(b)=&mut self.line_drag {b.to=c.world(p);}
        }
        if r.drag_stopped_by(PointerButton::Primary) {
            if let Some(mut drag)=self.line_drag.take() {
                drag.to=mouse.map_or(drag.to,|p|c.world(p));
                cx.client.edit("image.sample_line",&SAMPLE_LINE,json!({"area":cx.area,
                    "from":xy(unproject(drag.from,aspect)),"to":xy(unproject(drag.to,aspect)),"mapping":self.view_transform()}));
                self.sample_line=Some(drag);
                self.line_armed=false;
            }
            if let Some(drag)=self.mask_drag.take() {
                let add=self.mask_add.take();
                self.mask_edit(cx,drag.from,mouse.map_or(drag.to,|p|c.world(p)),add);
            }
            if let Some(mut gesture)=self.select_drag.take(){
                if let Some(p)=mouse.map(|p|c.world(p)){
                    if gesture.kind=="BOX"{gesture.path[1]=p;}
                    else if gesture.path.last()!=Some(&p){gesture.path.push(p);}
                }
                self.region_select(cx,gesture);
            }
        }
        if r.clicked()&&let Some(pos)=mouse.filter(|&p|free(p)) {
            if matches!(self.mode.as_str(),"UV"|"MASK")&&self.tool=="builtin.select_circle"&&!self.add_point {
                self.region_select(cx,RegionSelect{kind:"CIRCLE",mode:select_mode,path:vec![c.world(pos)]});
            }
            else if self.mode=="MASK"&&(mods.ctrl||self.add_point) {
                self.mask_edit(cx,c.world(pos),c.world(pos),Some(mods.shift));
            }
            else if matches!(self.mode.as_str(),"UV"|"MASK")&&self.tool=="builtin.cursor" {
                self.cursor=unproject(c.world(pos),self.aspect);
                op(cx,"uv.cursor_set",json!({"location":xy(self.cursor)}));
            }
            else if !self.tool.starts_with("builtin.annotate") {self.selection(cx,c.world(pos),mods.shift,mods.alt||self.tool=="builtin.sample");}
        }
        if r.secondary_clicked() && mods.shift && self.mode=="UV" && let Some(p)=mouse.filter(|&p|free(p)) {
            self.cursor=unproject(c.world(p),self.aspect);op(cx,"uv.cursor_set",json!({"location":xy(self.cursor)}));
        }
    }

    fn texture(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas) {
        let visible=c.visible().expand2(vec2(self.aspect,1.0));
        let tiles:Vec<u32>=self.tiles.iter().filter(|(n,_)| tile_rect(*n,self.aspect).intersects(visible)).map(|x|x.0).collect();
        let repeat=self.display.repeat&&self.tiles.is_empty();
        let format=self.display.stereo.then_some(self.display.format);
        let stem=format!("{}:{}:{}:{:?}:{}:{}:{}:{repeat}:{format:?}",self.name,self.channels,self.render_slot,self.image_frame,
            self.display.view,self.display.layer,self.display.pass);
        if stem!=self.stamp_key {self.stamp_key=stem;self.pixels.refresh=true;self.error=None;}
        if !self.name.is_empty() {
            self.pixels.fetch(ui,cx,false,&self.channels,if self.tiles.is_empty(){&[1001]}else{&tiles},repeat);
            if let Some(error)=&self.pixels.error {self.error=Some(error.clone());}
        } else {
            if self.pixels.refresh {
                self.pixels.images.clear();
                self.pixels.reset(cx.client.revision());
            }
            return;
        }
        if self.tiles.is_empty() {
            let rect=c.rect(self.image_bounds());
            if repeat&&rect.is_positive() {
                let clip=c.painter.clip_rect().intersect(c.response.rect);
                checker(c,clip);
                self.pixels.draw_repeat(c,rect,clip);
            } else if rect.intersects(c.painter.clip_rect()) {
                checker(c,rect);
                self.pixels.draw(c,1001,rect);
                c.painter.rect_stroke(rect,0.0,Stroke::new(1.0,ui.visuals().widgets.noninteractive.bg_stroke.color),StrokeKind::Inside);
            }
        } else {
            for (i,(n,label)) in self.tiles.iter().enumerate() {
                let rect=c.rect(tile_rect(*n,self.aspect));
                if !rect.intersects(c.painter.clip_rect()) {continue;}
                checker(c,rect);self.pixels.draw(c,*n,rect);
                let color=if self.tile==i {ui.visuals().selection.stroke.color}else{ui.visuals().weak_text_color()};
                c.painter.rect_stroke(rect,0.0,Stroke::new(1.0,color),StrokeKind::Inside);
                c.painter.text(rect.left_top()+vec2(6.0,5.0),Align2::LEFT_TOP,if label.is_empty(){n.to_string()}else{format!("{n}  {label}")},FontId::monospace(12.0),color);
            }
        }
    }

    fn image_bounds(&self)->Rect {
        let base=tile_rect(1001,self.aspect);
        let scale=match self.display.stereo.then_some(self.display.format[0]) {
            Some(3)=>vec2(2.,1.),Some(4)=>vec2(1.,2.),_=>Vec2::splat(1.),
        };
        Rect::from_center_size(base.center(),base.size()*scale)
    }

    fn canvas(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,blocked:&[Rect]) {
        let dirty=self.viewport.size()!=ui.available_size()||self.restore_view.is_some()||self.frame.is_some();
        self.viewport=ui.available_rect_before_wrap();
        if let Some([zoom,x,y])=self.restore_view.take() {
            let height=self.dimensions.y;
            self.view=View {center:pos2(self.aspect*0.5+x/height,0.5+y/height),zoom:zoom*height};
        }
        match self.frame.take() {
            Some(Frame::All{fit}) if self.viewport.is_positive()=>{
                let bounds=if self.name.is_empty(){
                    let shape=self.grid.shape.max(Vec2::splat(1.0));
                    Rect::from_min_size(Pos2::ZERO,vec2(shape.x*self.aspect,shape.y))
                } else {
                    self.tiles.iter().fold(self.image_bounds(),|a,(n,_)|a.union(tile_rect(*n,self.aspect)))
                };
                let pixels=bounds.size()*self.dimensions.y;
                let zoom=if fit {
                    let scale=self.viewport.size()/(pixels+Vec2::splat(10.0));
                    scale.x.min(scale.y)
                } else {
                    let scale=self.viewport.size()/pixels;
                    scale.x.min(scale.y).min(1.0).log2().floor().exp2()
                };
                self.view=View{center:bounds.center(),zoom:zoom*self.dimensions.y};
            }
            Some(Frame::Selected)=>{
                if let Some(bounds)=self.uv.selected_bounds {self.view.fit(self.viewport,bounds);}
            }
            _=>{}
        }
        if dirty&&self.viewport.is_positive()&&self.snapshot.is_some()&&(!self.name.is_empty()||self.mode=="UV"||self.mode=="MASK") {
            self.save_view(cx);
        }
        let before=self.view;
        let c=self.view.show(ui,blocked,[f32::EPSILON,1.0/f32::EPSILON],self.zoom_to_mouse,|input|{
            let steps=input.events.iter().filter_map(|event|match event {
                egui::Event::MouseWheel{unit,delta,modifiers,..} if !modifiers.ctrl&&!modifiers.command=>
                    Some(if *unit==egui::MouseWheelUnit::Point {delta.y/120.0}else{delta.y}),
                _=>None,
            }).sum::<f32>();
            image_zoom_step(steps)
        });
        self.input(ui,cx,&c,before,blocked);
        c.background(Color32::from_gray(51));
        self.texture(ui,cx,&c);
        if self.overlays&&(self.name.is_empty()||self.grid.over_image) {
            self.grid.draw(&c,self.aspect,self.dimensions,self.name.is_empty());
        }
        if let Some(line)=self.line_drag.as_ref().or(self.sample_line.as_ref()) {
            draw_sample_line(&c,[c.screen(line.from),c.screen(line.to)],ui.visuals().selection.stroke);
        }
        if self.mode=="UV" && self.overlays && !self.uv.corners.is_empty() {
            self.uv.draw(&c,self.transform.map(|(p,_)|p),self.stretch.then_some(self.stretch_type.as_str()),self.faces,self.stretch_opacity,&self.uv_mode);
            cursor(&c,c.screen(project(self.cursor,self.aspect)));
        }
        if self.mode=="MASK" && self.overlays {
            self.draw_mask(&c);
            if let Some(drag)=&self.mask_drag {
                let [a,b]=[c.screen(drag.from),c.screen(drag.to)];
                let color=ui.visuals().selection.stroke.color;
                c.painter.line_segment([a,b],Stroke::new(1.0,color));
                for p in [a,b] {c.painter.circle_stroke(p,3.0,Stroke::new(1.0,color));}
            }
        }
        if self.mode=="PAINT" && !self.name.is_empty()
            && let Some(p)=ui.input(|i|i.pointer.hover_pos()).filter(|p|c.response.rect.contains(*p)&&!blocked.iter().any(|r|r.contains(*p))) {
            let size=(0.5*self.brush_size/self.dimensions.y*c.view.zoom).max(1.0);
            c.painter.circle_stroke(p,size,Stroke::new(1.0,ui.visuals().text_color()));
            if let Some(stroke)=&self.paint {
                for pair in stroke.points.windows(2) {
                    c.painter.line_segment([&pair[0],&pair[1]].map(|x|c.screen(project(x.uv,self.aspect))),Stroke::new(size*2.0,stroke.color));
                }
                if let Some(p)=stroke.points.first(){c.painter.circle_filled(c.screen(project(p.uv,self.aspect)),size,stroke.color);}
            }
        }
        if let Some(gesture)=&self.select_drag {
            match gesture.kind {
                "BOX"=>{
                    let rect=c.rect(Rect::from_two_pos(gesture.path[0],gesture.path[1]));
                    c.painter.rect_filled(rect,0.0,ui.visuals().selection.bg_fill.gamma_multiply(0.4));
                    c.painter.rect_stroke(rect,0.0,ui.visuals().selection.stroke,StrokeKind::Inside);
                }
                "LASSO"=>{
                    let mut points=gesture.path.iter().map(|&p|c.screen(p)).collect::<Vec<_>>();
                    if points.len()>2{points.push(points[0]);}
                    c.painter.line(points,Stroke::new(1.0,Color32::WHITE));
                }
                _=>{
                    let at=ui.input(|i|i.pointer.hover_pos()).unwrap_or_else(||c.screen(gesture.path[0]));
                    c.painter.circle_stroke(at,25.,Stroke::new(1.0,Color32::WHITE));
                }
            }
        }
        if self.mode=="VIEW" && let Some(sample)=&self.sample {
            let [r,g,b,a]=sample.rgba;
            let label=format!("Tile {} · {}, {}    R {r:.4}  G {g:.4}  B {b:.4}  A {a:.4}",
                sample.tile,sample.pixel[0],sample.pixel[1]);
            let position=c.response.rect.left_bottom()+vec2(12.0,-11.0);
            let galley=c.painter.layout_no_wrap(label,FontId::monospace(12.0),ui.visuals().text_color());
            let rect=Rect::from_min_size(position-vec2(0.0,galley.size().y),galley.size()).expand(6.0);
            c.painter.rect_filled(rect,3.0,ui.visuals().extreme_bg_color);
            c.painter.galley(rect.min+Vec2::splat(6.0),galley,ui.visuals().text_color());
        }
        if let Some(message)=self.error.as_deref().or_else(||self.snapshot.is_none().then_some("Loading Image Editor…")) {
            c.painter.text(c.response.rect.center(),Align2::CENTER_CENTER,message,
                FontId::proportional(14.0),ui.visuals().weak_text_color());
        }
    }

    fn navigation_gizmos(&mut self,ui:&mut Ui,cx:&mut Cx<'_>,navigation:Rect) {
        if !navigation.is_positive() {return;}
        for (index,icon,label) in [(0,"VIEWZOOM","Zoom View"),(1,"VIEW_PAN","Pan View")] {
            let rect=Rect::from_min_size(navigation.min+vec2(0.,30.*index as f32),Vec2::splat(24.));
            let response=ui.interact(rect,ui.id().with(label),Sense::drag()).on_hover_text(label);
            if let Some(image)=crate::layout_data::icons::image(ui,icon) {
                ui.put(rect.shrink(4.0),image.alt_text(label));
            }
            if response.drag_started() {self.navigation_start=Some(self.view);}
            if let Some(start)=self.navigation_start&&response.dragged() {
                let delta=response.total_drag_delta().unwrap_or(Vec2::ZERO);
                if index==0 {self.view.zoom=(start.zoom*((delta.x-delta.y)*0.01).exp()).clamp(f32::EPSILON,1.0/f32::EPSILON);}
                else {self.view.center=start.center-vec2(delta.x,-delta.y)/start.zoom;}
            }
            if response.drag_stopped() && self.navigation_start.take().is_some() { self.save_view(cx); }
        }
    }

    fn view_transform(&self)->[f32;7]{
        let center=self.view.center;
        let d=self.dimensions;
        [self.view.zoom/d.y,(center.x-self.aspect*0.5)*d.y,(center.y-0.5)*d.y,d.x,d.y,
            self.viewport.width(),self.viewport.height()]
    }

    fn save_view(&self,cx:&mut Cx<'_>) {
        cx.client.edit("Image Editor navigation",&NAVIGATE,json!({"area":cx.area,"mapping":self.view_transform()}));
    }

    fn uv_pivot_center(&self)->Option<Pos2>{
        let bounds=self.uv.selected_bounds?;
        match self.uv_pivot {
            UvPivot::Bounds=>Some(bounds.center()),
            UvPivot::Cursor=>Some(project(self.cursor,self.aspect)),
            UvPivot::Median=>self.uv.center,
        }
    }

    fn mask_selection_center(&self)->Option<Pos2>{
        let mut bounds=Rect::NOTHING;
        for p in self.splines.iter().flat_map(|s|&s.points){
            if p.selected {bounds.extend_with(p.co);}
            if p.sl {bounds.extend_with(p.left);}
            if p.sr {bounds.extend_with(p.right);}
        }
        bounds.is_finite().then(||bounds.center())
    }

    fn draw_mask(&self,c:&Canvas) {
        let line=Color32::from_rgb(85,217,187);
        let orange=Color32::from_rgb(255,152,65);
        let view=c.visible();
        for spline in &self.splines {
            for (i,p) in spline.points.iter().enumerate() {
                if let Some(q)=spline.points.get(i+1).or_else(||spline.closed.then(||spline.points.first()).flatten()) {
                    let curve=[p.co,p.right,q.left,q.co];
                    if curve.into_iter().fold(Rect::NOTHING,|r,p|r.union(Rect::from_min_max(p,p))).intersects(view) {
                        c.painter.add(egui::epaint::CubicBezierShape::from_points_stroke(curve.map(|p|c.screen(p)),false,Color32::TRANSPARENT,Stroke::new(1.5,line)));
                    }
                }
                if view.contains(p.co) {
                    let at=c.screen(p.co);
                    c.painter.circle_filled(at,3.2,if p.selected{orange}else{line});
                    if p.selected||p.sl||p.sr {
                        for (h,sel) in [(p.left,p.sl),(p.right,p.sr)] {
                            let h=c.screen(h);
                            c.painter.line_segment([at,h],Stroke::new(1.0,line));
                            c.painter.circle_stroke(h,3.0,Stroke::new(1.2,if sel{orange}else{line}));
                        }
                    }
                }
            }
        }
    }
}

impl Editor for Image {
    fn space(&self)->Space {self.space}
    fn active_tool_keymap(&self)->Option<&'static str>{
        Some(match (self.mode.as_str(),self.tool.as_str()){
            ("VIEW","builtin.sample")=>"Image Editor Tool: Sample",
            ("UV","builtin.cursor")=>"Image Editor Tool: Uv, Cursor",
            ("UV","builtin.select")=>"Image Editor Tool: Uv, Tweak",
            ("UV","builtin.select_box")=>"Image Editor Tool: Uv, Select Box",
            ("UV","builtin.select_circle")=>"Image Editor Tool: Uv, Select Circle",
            ("UV","builtin.select_lasso")=>"Image Editor Tool: Uv, Select Lasso",
            ("UV","builtin.move")=>"Image Editor Tool: Uv, Move",
            ("UV","builtin.rotate")=>"Image Editor Tool: Uv, Rotate",
            ("UV","builtin.scale")=>"Image Editor Tool: Uv, Scale",
            ("MASK","builtin.cursor")=>"Image Editor Tool: Mask, Cursor",
            ("MASK","builtin.select")=>"Image Editor Tool: Mask, Tweak",
            ("MASK","builtin.select_box")=>"Image Editor Tool: Mask, Select Box",
            ("MASK","builtin.select_circle")=>"Image Editor Tool: Mask, Select Circle",
            ("MASK","builtin.select_lasso")=>"Image Editor Tool: Mask, Select Lasso",
            ("MASK","builtin.move")=>"Image Editor Tool: Mask, Move",
            ("MASK","builtin.rotate")=>"Image Editor Tool: Mask, Rotate",
            ("MASK","builtin.scale")=>"Image Editor Tool: Mask, Scale",
            ("MASK","builtin.transform")=>"Image Editor Tool: Mask, Transform",
            _=>return None,
        })
    }
    fn owns_pointer_binding(&self,id:&str)->bool{
        matches!(id,"image.sample"|"uv.cursor_set"|"uv.select"|"uv.select_box"|"uv.select_circle"|"uv.select_lasso"|
            "mask.cursor_set"|"mask.select"|"mask.select_box"|"mask.select_circle"|"mask.select_lasso"|
            "transform.translate"|"transform.rotate"|"transform.resize")
    }
    fn begin_editor_transform(&mut self,id:&str,args:&Value,region:&'static str,origin:Option<Pos2>,
        _release:Option<PointerButton>)->bool
    {
        // The view is the studio's own, and the daemon cannot run the modal line.
        match id {
            "image.view_all"=>{self.frame=Some(Frame::All{fit:bit(args.get("fit_view"))});true}
            "image.view_selected" if self.mode=="UV"=>{self.frame=Some(Frame::Selected);true}
            "image.view_zoom_ratio"=>{
                self.view.zoom=self.dimensions.y*args["ratio"].as_f64().unwrap_or(1.0) as f32;
                self.view_changed_at=Some(f64::NEG_INFINITY);
                true
            }
            "image.view_zoom_in"|"image.view_zoom_out"=>{
                let steps=if id=="image.view_zoom_in" {1.0}else{-1.0};
                let zoom=(self.view.zoom*image_zoom_step(steps)).clamp(f32::EPSILON,1.0/f32::EPSILON);
                let center=self.viewport.center();
                let anchor=origin.filter(|_|self.zoom_to_mouse).unwrap_or(center);
                self.view.zoom_at(center,anchor,zoom);
                self.view_changed_at=Some(f64::NEG_INFINITY);
                true
            }
            "image.sample_line"=>{self.line_armed=true;true}
            "transform.translate"|"transform.rotate"|"transform.resize" if self.mode=="UV"&&region=="WINDOW"=>{
                if let Some(center)=self.uv_pivot_center() {
                    let tool=match id {"transform.rotate"=>Transform::Rotate,"transform.resize"=>Transform::Scale,_=>Transform::Move};
                    let p=origin.unwrap_or_else(||self.viewport.center())-self.viewport.center();
                    let from=self.view.center+vec2(p.x,-p.y)/self.view.zoom;
                    self.transform=Some((Pose{tool,center,from,to:from,pixel_size:1.0/self.view.zoom},false));
                }
                true
            }
            _=>self.begin_transform(id),
        }
    }
    fn body(&mut self,ui:&mut Ui,cx:&mut Cx<'_>){
        self.sync(cx);
        crate::layout_data::tool_header(ui,cx);
        let window=ui.available_rect_before_wrap();
        let shelf=if self.mode=="PAINT"&&self.shelf_visible {
            Rect::from_min_max(pos2(window.left(),(window.bottom()-83.0).max(window.top())),window.max)
        } else {Rect::NOTHING};
        let above_shelf=if shelf.is_positive(){Rect::from_min_max(window.min,pos2(window.right(),shelf.top()))}else{window};
        let regions=Regions::new(cx,above_shelf,self.sidebar,self.toolbar);
        let [side,tools]=regions.blocked();
        let right=if side.is_positive(){side.left()}else{window.right()};
        let navigation=if self.navigation {
            Rect::from_min_size(pos2(right-34.0,window.top()+12.0),vec2(24.0,54.0))
        } else {Rect::NOTHING};
        self.canvas(ui,cx,&[side,tools,navigation,shelf]);
        regions.draw_sidebar(ui,cx,&mut self.sidebar_category);
        let groups=match self.mode.as_str() {"UV"=>UV_TOOLS,"MASK"=>MASK_TOOLS,"PAINT"=>PAINT_TOOLS,_=>VIEW_TOOLS};
        regions.draw_toolbar(ui,cx,"IMAGE_EDITOR",&self.tool,groups);
        regions.action_zone(ui,cx,above_shelf);
        self.navigation_gizmos(ui,cx,navigation);
        if shelf.is_positive(){self.shelf.show(ui,cx,shelf,&self.active_brush);}
    }
}


fn image_zoom_step(steps:f32)->f32 {
    (steps/3.0).exp2()
}

const VIEW_TOOLS:&[&[regions::Tool]]=&[
    &[regions::tool("builtin.sample","Sample","EYEDROPPER")],regions::ANNOTATE,
];
const UV_TOOLS:&[&[regions::Tool]]=&[
    regions::SELECT,&[regions::tool("builtin.cursor","Cursor","CURSOR")],&[],
    &[regions::tool("builtin.move","Move","GESTURE_PAN")],
    &[regions::tool("builtin.rotate","Rotate","GESTURE_ROTATE")],
    &[regions::tool("builtin.scale","Scale","GESTURE_ZOOM")],
    &[regions::tool("builtin.transform","Transform","DRIVER_TRANSFORM")],&[],
    regions::ANNOTATE,
];
const MASK_TOOLS:&[&[regions::Tool]]=UV_TOOLS;
const PAINT_TOOLS:&[&[regions::Tool]]=&[
    &[regions::tool("builtin.brush","Brush","BRUSH_DATA")],
    &[regions::tool("builtin.blur","Soften","BRUSH_DATA")],
    &[regions::tool("builtin.smear","Smear","BRUSH_DATA")],
    &[regions::tool("builtin.clone","Clone","BRUSH_DATA")],
    &[regions::tool("builtin.fill","Fill","BRUSH_DATA")],
    &[regions::tool("builtin.mask","Mask","BRUSH_DATA")],&[],regions::ANNOTATE,
];

#[derive(Default)]
struct ImageDisplay {
    repeat:bool,stereo:bool,stereo_available:bool,format:[i64;4],depth:bool,view:usize,layer:usize,pass:usize,
    views:Vec<String>,layers:Vec<String>,passes:Vec<String>,
}

impl ImageDisplay {
    fn from(v:&Value)->Self {
        Self {repeat:bit(v.get("repeat")),stereo:bit(v.get("stereo")),stereo_available:bit(v.get("stereo_available")),
            format:std::array::from_fn(|i|v["stereo_format"][i].as_i64().unwrap_or(0)),depth:bit(v.get("depth")),
            view:index(v.get("view")),layer:index(v.get("layer")),pass:index(v.get("pass")),
            views:list(&v["views"]).map(owned).collect(),layers:list(&v["layers"]).map(owned).collect(),
            passes:list(&v["passes"]).map(owned).collect()}
    }

}

struct ImageSample { pixel:[usize;2],tile:u64,rgba:[f32;4] }
impl ImageSample {
    fn from(value:&Value)->Option<Self> {
        if value.is_null() {return None;}
        Some(Self {pixel:[index(value["pixel"].get(0)),index(value["pixel"].get(1))],
            tile:value["tile"].as_u64().unwrap_or(1001),
            rgba:std::array::from_fn(|i|float(value["rgba"].get(i)))})
    }
}

struct TileTexture { texture:TextureHandle, normalized:Rect, origin:[usize;2] }
struct Raster { number:u32,size:[usize;2],chunks:Vec<TileTexture>,alternate:Vec<TileTexture>,version:String }

fn raster_chunk(chunk:&Value)->Option<([usize;2],ColorImage)> {
    let [x,y,w,h]=std::array::from_fn(|i|index(chunk.get(i)));
    let expect=w.checked_mul(h)?.checked_mul(4)?;
    let bytes=base64(s(&chunk[4]),expect)?;
    Some(([x,y],ColorImage::from_rgba_unmultiplied([w,h],&bytes)))
}
impl Raster {
    fn parts(&self,ctx:&egui::Context)->&[TileTexture] {
        if self.alternate.is_empty(){return &self.chunks;}
        ctx.request_repaint();
        if ctx.cumulative_frame_nr()&1==0{&self.chunks}else{&self.alternate}
    }
}
#[derive(Default)]
pub(super) struct Pixels {
    images:std::collections::HashMap<u32,Raster>,
    received:std::collections::HashSet<u32>,
    in_flight:Option<u32>,
    serial:u64,
    revision:u64,
    refresh:bool,
    offset:Vec2,
    zoom:f32,
    error:Option<String>,
}
impl Pixels {
    fn reset(&mut self,revision:u64) {
        self.received.clear();
        self.serial=self.serial.wrapping_add(1);
        self.revision=revision;
        self.refresh=false;
        self.error=None;
    }
    fn fetch(&mut self,ui:&Ui,cx:&mut Cx<'_>,backdrop:bool,channels:&str,wanted:&[u32],repeat:bool) {
        let revision=cx.client.revision();
        if self.refresh||backdrop&&self.revision!=revision {self.reset(revision);}
        let cap=ui.input(|i|i.max_texture_side);
        if cap==0 {return;}
        let needed=|tile:&u32| wanted.contains(tile);
        self.images.retain(|tile,_|needed(tile));
        self.received.retain(needed);
        // Only one transfer may be pending. A large UDIM grid must not queue every
        // visible tile on the session thread, or retain their encoded responses.
        let Some(tile)=self.in_flight.or_else(||wanted.iter().copied()
            .find(|n|!self.received.contains(n))) else{return;};
        self.in_flight=Some(tile);
        let key=format!("studio-raster:{}:{backdrop}",cx.area);
        let previous=self.images.get(&tile).map(|image|image.version.as_str());
        let Some((_,result))=cx.client.query_serial(&key,&RASTER,json!({"area":cx.area,"backdrop":backdrop,
            "channels":channels,"tile":tile,"max_texture":cap,"serial":self.serial,"repeat":repeat,"previous":previous}))else{return;};
        self.in_flight=None;
        match result {
            Ok(r) if r["serial"].as_u64()==Some(self.serial)&&r["tile"].as_u64()==Some(u64::from(tile))&&needed(&tile)=>{
                self.received.insert(tile);
                if let Some(err)=r["error"].as_str() { self.images.remove(&tile);self.error=Some(err.to_owned()); }
                else { self.install(ui,&key,tile,r,repeat); }
            }
            Err(err) if needed(&tile)=>{
                self.images.remove(&tile);
                self.error=Some(err.clone());
                self.received.insert(tile);
            }
            _=>{}
        }
        cx.client.invalidate(&key);
        if wanted.iter().any(|n|!self.received.contains(n)) {
            ui.ctx().request_repaint();
        }
    }
    fn install(&mut self,ui:&Ui,key:&str,tile:u32,result:&Value,repeat:bool) {
        self.offset=point(&result["view"]["offset"]).unwrap_or_default().to_vec2();
        self.zoom=result["view"]["zoom"].as_f64().unwrap_or(1.0)as f32;
        let image=&result["image"];
        let w=index(image.get("w"));let h=index(image.get("h"));
        if w==0||h==0 { self.images.remove(&tile);return; }
        let options=if repeat{TextureOptions::LINEAR_REPEAT}else{TextureOptions::LINEAR};
        let version=owned(&image["version"]);
        if image["partial"].as_bool()==Some(true) {
            let patched=(||{
                let raster=self.images.get_mut(&tile).filter(|r|r.size==[w,h]&&r.alternate.is_empty())?;
                for chunk in list(&image["chunks"]) {
                    let (origin,data)=raster_chunk(chunk)?;
                    let patch_size=data.size();
                    let part=raster.chunks.iter_mut().find(|part|{
                        let size=part.texture.size();
                        (0..2).all(|i|origin[i]>=part.origin[i]&&origin[i]+patch_size[i]<=part.origin[i]+size[i])
                    })?;
                    part.texture.set_partial([origin[0]-part.origin[0],origin[1]-part.origin[1]],data,options);
                }
                raster.version=version;
                Some(())
            })();
            if patched.is_none() {self.images.remove(&tile);self.received.remove(&tile);}
            return;
        }
        let load=|field:&str|list(&image[field]).filter_map(|chunk|{
            let (origin,data)=raster_chunk(chunk)?;
            let [x,y]=origin;
            let [bw,bh]=data.size();
            let texture=ui.ctx().load_texture(format!("{key}:{tile}:{field}:{x}:{y}"),data,options);
            let normalized=Rect::from_min_max(pos2(x as f32/w as f32,y as f32/h as f32),pos2((x+bw)as f32/w as f32,(y+bh)as f32/h as f32));
            Some(TileTexture{texture,normalized,origin})
        }).collect::<Vec<_>>();
        self.images.insert(tile,Raster{number:tile,size:[w,h],chunks:load("chunks"),alternate:load("alternate"),version});
    }
    fn draw(&self,c:&Canvas,n:u32,image:Rect) {
        let Some(tile)=self.images.get(&n)else{return;};
        for part in tile.parts(c.painter.ctx()) {
            let expand=|p:Pos2|image.min+vec2(image.width()*p.x,image.height()*p.y);
            let rect=Rect::from_min_max(expand(part.normalized.min),expand(part.normalized.max));
            if rect.intersects(c.painter.clip_rect()) {
                c.painter.image(part.texture.id(),rect,Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),Color32::WHITE);
            }
        }
    }
    fn draw_repeat(&self,c:&Canvas,base:Rect,clip:Rect) {
        if !clip.is_positive() {return;}
        if let Some(tile)=self.images.get(&1001)&&let Some(part)=tile.parts(c.painter.ctx()).first() {
            let uv=|p:Pos2|((p-base.min)/base.size()).to_pos2();
            c.painter.image(part.texture.id(),clip,Rect::from_min_max(uv(clip.min),uv(clip.max)),Color32::WHITE);
        }
    }
    pub(super) fn draw_backdrop(&mut self,ui:&Ui,cx:&mut Cx<'_>,c:&Canvas)->Option<Rect> {
        self.fetch(ui,cx,true,"COLOR",&[1001],false);
        let img=self.images.get(&1001)?;
        let size=vec2(img.size[0] as f32,img.size[1]as f32)*self.zoom;
        let rect=Rect::from_center_size(c.response.rect.center()+vec2(self.offset.x,-self.offset.y),size);
        self.draw(c,img.number,rect);
        Some(rect)
    }
}

pub(super) fn base64(source:&str,len:usize)->Option<Vec<u8>> {
    if source.len()!=len.div_ceil(3).checked_mul(4)? {return None;}
    let value=|byte|match byte{b'A'..=b'Z'=>Some(byte-b'A'),b'a'..=b'z'=>Some(byte-b'a'+26),b'0'..=b'9'=>Some(byte-b'0'+52),b'+'=>Some(62),b'/'=>Some(63),b'='=>Some(0),_=>None};
    let mut output=Vec::with_capacity(len);
    for q in source.as_bytes().chunks_exact(4) {
        let [a,b,c,d]=[value(q[0])?,value(q[1])?,value(q[2])?,value(q[3])?];
        output.push(a<<2|b>>4);
        if output.len()<len {output.push(b<<4|c>>2);}
        if output.len()<len {output.push(c<<6|d);}
    }
    Some(output)
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub(crate) enum ScopeMode { Histogram, Waveform, Vectorscope, SampleLine }
fn draw_sample_line(c:&Canvas,ends:[Pos2;2],stroke:Stroke) {
    c.painter.line_segment(ends,stroke);
    for p in ends {c.painter.circle_stroke(p,3.0,stroke);}
}
#[derive(Default)]
pub(crate) struct Scope {
    serial:u64, ready:bool,
    hist:Vec<Vec<f32>>, line:Vec<Vec<f32>>, wave:Vec<Vec<u64>>, vector:Vec<u64>, size:[usize;2],
    density_texture:Option<(ScopeMode,TextureHandle)>,
    error:Option<String>,
}
impl Scope {
    pub(crate) fn refresh(&mut self) {self.serial=self.serial.wrapping_add(1);self.ready=false;}
    pub(crate) fn fetch(&mut self,ui:&Ui,cx:&mut Cx<'_>) {
        if self.ready {return;}
        let key=format!("studio-scopes:{}",cx.area);
        let Some((_,answer))=cx.client.query_serial(&key,&SCOPES,json!({"area":cx.area,"serial":self.serial}))else{return;};
        match answer {
            Ok(v) if v["serial"].as_u64()==Some(self.serial)=>{
                self.line=scope_lines(&v["line"]);
                let v=&v["scopes"];
                self.hist=scope_lines(&v["histogram"]);
                let density=|row:&Value|list(row).map(|x|x.as_u64().unwrap_or(0)).collect::<Vec<_>>();
                self.wave=list(&v["waveform"]).map(density).collect();
                self.vector=density(&v["vectorscope"]);
                self.size=std::array::from_fn(|i|index(v["scope_size"].get(i)));
                self.density_texture=None;
                self.error=None;
                self.ready=true;
            }
            Ok(_)=>ui.ctx().request_repaint(),
            Err(error)=>{self.error=Some(error.clone());self.ready=true;}
        }
        cx.client.invalidate(&key);
    }
    pub(crate) fn draw(&mut self,ui:&mut Ui,mode:ScopeMode){
        if let Some(error)=&self.error {ui.colored_label(ui.visuals().error_fg_color,error);return;}
        let size=vec2(ui.available_width(),if mode==ScopeMode::Vectorscope {ui.available_width()}else{140.0});
        let(r,p)=ui.allocate_painter(size,Sense::hover());
        p.rect_filled(r.rect,2.0,ui.visuals().extreme_bg_color);
        for i in 1..4 {
            let point=r.rect.min+r.rect.size()*i as f32/4.0;
            let ink=Stroke::new(1.0,ui.visuals().widgets.noninteractive.bg_stroke.color);
            p.hline(r.rect.x_range(),point.y,ink);p.vline(point.x,r.rect.y_range(),ink);
        }
        if matches!(mode,ScopeMode::Histogram|ScopeMode::SampleLine) {
            let values=if mode==ScopeMode::SampleLine{&self.line}else{&self.hist};
            if mode==ScopeMode::SampleLine&&values.is_empty() {
                p.text(r.rect.center(),Align2::CENTER_CENTER,"Drag a line on the image",FontId::proportional(12.0),ui.visuals().weak_text_color());
            }
            for (channel,ink) in values.iter().zip([Color32::LIGHT_GRAY,Color32::LIGHT_RED,Color32::LIGHT_GREEN,Color32::LIGHT_BLUE,Color32::LIGHT_YELLOW]) {
                let bins=channel.len().saturating_sub(1).max(1) as f32;
                let points=channel.iter().enumerate().map(|(i,n)|pos2(r.rect.left()+r.rect.width()*i as f32/bins,r.rect.bottom()-r.rect.height()*n)).collect();
                p.add(egui::Shape::line(points,Stroke::new(1.0,ink)));
            }
        }else{
            if self.density_texture.as_ref().is_none_or(|(cached,_)|*cached!=mode) {
                let channels=if mode==ScopeMode::Waveform {self.wave.as_slice()} else {std::slice::from_ref(&self.vector)};
                let [w,h]=self.size;
                let Some(len)=w.checked_mul(h).filter(|&n|n>0) else{return;};
                if channels.is_empty()||channels.iter().any(|channel|channel.len()!=len) {return;}
                let density=[0,1,2].map(|i|channels.get(i).map(Vec::as_slice));
                let log=channels.iter().flatten().copied().max().unwrap_or(1).max(1) as f32;
                let intensity=|v:u64| ((1.0+v as f32).ln()/(1.0+log).ln()*255.0)as u8;
                let pixels=(0..h).rev().flat_map(|y|(0..w).map(move |x| {
                    let at=y*w+x;
                    let [r,g,b]=density.map(|channel|channel.map_or(0,|row|intensity(row[at])));
                    if channels.len()==1 {Color32::from_rgba_premultiplied(r,r,r,r)}
                    else {Color32::from_rgba_premultiplied(r,g,b,r.max(g).max(b))}
                })).collect();
                let data=ColorImage::new([w,h],pixels);
                self.density_texture=Some((mode,ui.ctx().load_texture("image scope density",data,TextureOptions::NEAREST)));
            }
            if let Some((_,texture))=&self.density_texture {
                p.image(texture.id(),r.rect,Rect::from_min_max(Pos2::ZERO,pos2(1.0,1.0)),Color32::WHITE);
            }
        }
    }
}

fn scope_lines(v:&Value)->Vec<Vec<f32>> {list(v).map(|row|list(row).map(|x|float(Some(x))).collect()).collect()}

fn tile_rect(n:u32,aspect:f32)->Rect {let n=n.saturating_sub(1001);let x=(n%10)as f32*aspect;let y=(n/10)as f32;Rect::from_min_max(pos2(x,y),pos2(x+aspect,y+1.0))}
fn project(p:Pos2,aspect:f32)->Pos2 {pos2(p.x*aspect,p.y)}
fn unproject(p:Pos2,aspect:f32)->Pos2 {pos2(p.x/aspect,p.y)}
fn mask_to_image(p:Pos2,aspect:f32)->Pos2 {if aspect>=1.0 {pos2(p.x,(p.y-0.5)*aspect+0.5)}else{pos2((p.x-0.5)/aspect+0.5,p.y)}}
fn image_to_mask(p:Pos2,aspect:f32)->Pos2 {if aspect>=1.0 {pos2(p.x,(p.y-0.5)/aspect+0.5)}else{pos2((p.x-0.5)*aspect+0.5,p.y)}}
fn checker(c:&Canvas,rect:Rect){
    let clip=c.painter.clip_rect().intersect(rect);
    if !clip.is_positive(){return;}
    c.painter.rect_filled(clip,0.0,Color32::from_gray(57));
    let step=10.0;
    let start=((clip.min-rect.min)/step).floor();let end=((clip.max-rect.min)/step).ceil();
    for y in start.y as i32..end.y as i32 {for x in start.x as i32..end.x as i32 {
        if (x+y)&1==0 {let p=rect.min+vec2(x as f32*step,y as f32*step);c.painter.rect_filled(Rect::from_min_size(p,Vec2::splat(step)).intersect(clip),0.0,Color32::from_gray(79));}
    }}
}
fn cursor(c:&Canvas,p:Pos2){
    let dashed=|start:Vec2,end:Vec2,step:f32,dark:Color32|{
        let delta=end-start;
        let length=delta.length();
        let direction=delta/length;
        for i in 0..(length/step).ceil() as usize {
            let a=p+start+direction*(i as f32*step);
            let b=p+start+direction*(((i+1) as f32*step).min(length));
            c.painter.line_segment([a,b],Stroke::new(1.0,if i%2==0{dark}else{Color32::WHITE}));
        }
    };
    let diamond=[vec2(-12.8,0.0),vec2(0.0,-12.8),vec2(12.8,0.0),vec2(0.0,12.8)];
    for i in 0..diamond.len(){dashed(diamond[i],diamond[(i+1)%diamond.len()],4.0,Color32::RED);}
    for direction in [Vec2::X,-Vec2::X,Vec2::Y,-Vec2::Y]{
        dashed(direction*5.12,direction*25.6,1.0,Color32::BLACK);
    }
}
fn heat(n:f32,alpha:f32)->Color32 {
    let blend=0.5+0.5*n;
    let rgb=if n<=0.25 {[0.0,4.0*n,1.0]}
        else if n<=0.5 {[0.0,1.0,2.0-4.0*n]}
        else if n<=0.75 {[4.0*n-2.0,1.0,0.0]}
        else if n<=1.0 {[1.0,4.0-4.0*n,0.0]}
        else {[1.0,0.0,1.0]};
    let [r,g,b]=rgb.map(|c| (c*blend*255.0).round() as u8);
    Color32::from_rgba_unmultiplied(r,g,b,(alpha.clamp(0.0,1.0)*255.0).round() as u8)
}
fn arr(v:&Value)->&[Value]{v.as_array().map(Vec::as_slice).unwrap_or(&[])}
fn list(v:&Value)->impl Iterator<Item=&Value>{arr(v).iter()}
fn s(v:&Value)->&str{v.as_str().unwrap_or_default()}
fn owned(v:&Value)->String{s(v).to_owned()}
fn index(v:Option<&Value>)->usize{v.and_then(Value::as_u64).unwrap_or_default()as usize}
fn float(v:Option<&Value>)->f32{v.and_then(Value::as_f64).unwrap_or_default()as f32}
fn bit(v:Option<&Value>)->bool{v.is_some_and(|v|v.as_bool().unwrap_or_else(||v.as_u64().is_some_and(|u|u!=0)))}
fn op(cx:&mut Cx<'_>,id:&str,args:Value){cx.client.op_in(id,args,OpContext{area:cx.area,region:"WINDOW",exec:"EXEC_DEFAULT",members:json!({})});}
