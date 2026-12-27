use super::*;
use ba_blend::codec::BlockPayload;
use glam::{Mat4, Vec3};
use std::ops::Range;

#[path = "grease_vertex_color.rs"]
mod vertex_color;
#[path = "grease_annotation.rs"]
pub(super) mod annotation;
#[path = "grease_weight_edit.rs"]
mod weight_edit;
#[path = "grease_merge_distance.rs"]
mod merge_distance;
#[path = "grease_merge_endpoints.rs"]
mod merge_endpoints;
#[path = "grease_texture.rs"]
mod texture;
#[path = "grease_stroke_interpolation.rs"]
mod interpolation;
#[path = "grease_interpolation_geometry.rs"]
mod interpolation_geometry;
#[path = "grease_fill_stroke.rs"]
mod fill_stroke;
#[path = "grease_bake.rs"]
mod bake;
#[path = "grease_eval_transfer.rs"]
mod eval_transfer;
pub use bake::GpBakeSource;
pub use eval_transfer::{GpEvaluatedLayer,GpVectorAttribute,GpVectorGeometry};

type OpacityCut = (usize, Vec<(bool, Vec<(f32, f32)>)>);
type StrokeColumn<'a> = (&'a str, AttrType, u8, usize, &'a [u8]);

#[derive(Default)]
struct StrokeExtras<'a> {
    groups: &'a [String],
    weights: &'a [Vec<(usize, f32)>],
    knots: &'a [u8],
}
const POINT: u8 = 0;
const CURVE: u8 = 4;
const BOOLEAN: AttrType = AttrType(0);
const INT8: AttrType = AttrType(1);
const INT: AttrType = AttrType(3);
const FLOAT: AttrType = AttrType(5);
const FLOAT2: AttrType = AttrType(6);
const FLOAT3: AttrType = AttrType(7);
const COLOR: AttrType = AttrType(10);
const HIDE: i64 = 2;
const LOCK: i64 = 4;
const IGNORE_LOCKED_MATERIALS: i64 = 1 << 9;
const SELECTION: [&str; 3] = [".selection", ".selection_handle_left", ".selection_handle_right"];

fn attribute<'a>(d: Value<'a>, name: &str) -> Option<gp::Attribute<'a>> {
    gp::attr(d, gp::GEOMETRY, name)
}
fn int(a: Option<gp::Attribute<'_>>, i: usize, default: i32) -> i32 {
    a.and_then(|a| a.int(i)).unwrap_or(default)
}
fn float<const N: usize>(a: Option<gp::Attribute<'_>>, i: usize, default: [f32; N]) -> [f32; N] {
    a.and_then(|a| a.float(i)).unwrap_or(default)
}

struct Drawing<'a> {
    value: Value<'a>,
    offsets: Vec<usize>,
    material: Option<gp::Attribute<'a>>,
    selection: Option<gp::Attribute<'a>>,
    unlocked: bool,
}
impl<'a> Drawing<'a> {
    fn new(e: &'a NativeEngine, layer: Handle, drawing: Handle) -> Result<Self> {
        let value = expected(e, drawing, gp::DRAWING)?;
        Ok(Self {
            value, offsets: e.gp_offsets(drawing)?,
            material: attribute(value, "material_index"), selection: attribute(value, SELECTION[0]),
            unlocked: e.value(layer)?.int("base.flag") & IGNORE_LOCKED_MATERIALS != 0,
        })
    }
    fn curves(&self) -> impl Iterator<Item = (usize, Range<usize>)> + '_ {
        self.offsets.windows(2).enumerate().map(|(c, w)| (c, w[0]..w[1]))
    }
    fn count(&self, domain: u8) -> usize {
        if domain == CURVE { self.offsets.len() - 1 } else { self.offsets.last().copied().unwrap_or(0) }
    }
    fn material(&self, c: usize) -> i32 { int(self.material, c, 0) }
    fn editable(&self, styles: &[i64], c: usize) -> bool {
        self.unlocked || styles.get(self.material(c) as usize).is_none_or(|f| f & (HIDE | LOCK) == 0)
    }
    fn selected(&self, c: usize, span: Range<usize>) -> bool {
        span.into_iter().any(|p| gp_point_selection(self.selection, c, p))
    }
    fn picked(&self, styles: &[i64]) -> Vec<usize> {
        self.curves().filter_map(|(c, p)| (self.editable(styles, c) && self.selected(c, p)).then_some(c)).collect()
    }
    fn attr(&self, name: &str) -> Option<gp::Attribute<'a>> { attribute(self.value, name) }
}

fn patch<const N: usize>(
    e: &mut Edit<'_>, d: Key, name: &str, kind: AttrType, domain: u8, count: usize,
    default: [u8; N], changes: &[(usize, [u8; N])],
) -> Result<()> {
    let a = attribute(e.value(d)?, name);
    if changes.is_empty() && a.is_some() { return Ok(()); }
    if let Some(a) = a {
        if a.kind != kind || a.domain != domain {
            return Err(ShimError::invalid(format!("invalid {name} column")));
        }
        if !a.single() && a.record.ty() == "Attribute" && a.record.int("storage_type") == 0
            && let Some(data) = a.data().filter(|d| d.ty() == "AttributeArray" && d.ptr("sharing_info") == 0)
        {
            let key = Key::data(d.owner, data.ptr("data"));
            if changes.len() < count / 4 {
                for (i, value) in changes { e.patch_data(key, i * N, value)?; }
            } else {
                let dst = e.bytes_mut(key)?;
                for (i, value) in changes {
                    let start = i * N;
                    dst.get_mut(start..start + N).ok_or_else(|| ShimError::range("truncated stroke attribute"))?.copy_from_slice(value);
                }
            }
            return Ok(());
        }
    }
    let size = count.checked_mul(N).ok_or_else(|| ShimError::range("stroke attribute size overflow"))?;
    let mut bytes = Vec::with_capacity(size);
    if let Some(a) = a.filter(|a| !a.single()) {
        bytes.extend_from_slice(a.bytes().and_then(|raw| raw.get(..size)).ok_or_else(|| ShimError::range("truncated stroke attribute"))?);
    } else {
        let initial = a.and_then(|a| a.element(0)).unwrap_or(&default);
        for _ in 0..count { bytes.extend_from_slice(initial); }
    }
    for (i, value) in changes { bytes[i * N..(i + 1) * N].copy_from_slice(value); }
    attrs::store(e, d, gp::GEOMETRY, name, kind, domain, count, &bytes)
}

fn discard_custom_knots(e:&mut Edit<'_>,d:Key,count:usize)->Result<()> {
    let v=e.value(d)?;
    if v.ptr("geometry.custom_knots")==0 { return Ok(()); }
    if let Some(a)=attribute(v,"knots_mode") {
        let changes:Vec<_>=(0..count).filter(|&i|a.int(i)==Some(4)).map(|i|(i,[0])).collect();
        if !changes.is_empty() { patch(e,d,"knots_mode",INT8,CURVE,count,[0],&changes)?; }
    }
    e.ptr(d,"geometry.custom_knots",0)
}

fn discard_deform(e:&mut Edit<'_>,d:Key)->Result<()> {
    if e.value(d)?.ptr("geometry.point_data.layers")==0 { return Ok(()); }
    e.ptr(d,"geometry.point_data.layers",0)?;
    e.int(d,"geometry.point_data.totlayer",0)?;
    e.int(d,"geometry.point_data.maxlayer",0)?;
    e.field(d,"geometry.point_data.typemap")?.fill(0xff);
    Ok(())
}

fn floats<const N: usize, const WIDTH: usize>(v: [f32; N]) -> [u8; WIDTH] {
    let mut dst = [0; WIDTH];
    for (out, x) in dst.chunks_exact_mut(4).zip(v) { out.copy_from_slice(&x.to_le_bytes()); }
    dst
}

impl NativeEngine {
    pub fn gp_fit_screen_stroke(original:&[[f32;2]],points:&[[f32;2]],error:f32)->Result<Vec<[[f32;2];3]>> {
        crate::grease_pencil_curve_fit::fit_screen_stroke(original,points,error)
    }

    pub fn gp_patch_sample_bytes(
        &mut self,drawing:Handle,name:&str,kind:AttrType,default:u8,values:&[(usize,[u8;1])],
    )->Result<()> {
        if values.is_empty(){return Ok(());}
        self.writable(drawing)?;
        let (count,_)=gp::counts(self.value(drawing)?).ok_or_else(||ShimError::value("invalid Grease Pencil drawing"))?;
        if values.iter().any(|&(i,_)|i>=count){return Err(ShimError::range("Grease Pencil control point index"));}
        self.edit(|e|patch(e,drawing.key,name,kind,POINT,count,[default],values))
    }

    pub fn gp_pen_update_handles(&mut self,drawing:Handle,curve:usize)->Result<()>{
        let d=self.value(drawing)?;
        if int(attribute(d, "curve_type"), curve, 0) != 2 { return Ok(()); }
        let offsets=self.gp_offsets(drawing)?;
        let Some(w)=offsets.get(curve..curve+2) else{return Ok(());};
        if w[1]<=w[0]+1{return Ok(());}
        let [start,end]=[w[0],w[1]];
        let at=|name|attribute(d,name);
        let p=|i|Vec3::from_array(float(at("position"),i,[0.;3]));
        let handles=[at("handle_left"),at("handle_right")];
        let types=[at("handle_type_left"),at("handle_type_right")];
        let cyclic=int(at("cyclic"),curve,0)!=0;
        let mut updates:[Vec<(usize,[f32;3])>;2]=[Vec::new(),Vec::new()];
        for i in start..end {
            let ty=types.map(|a|int(a,i,0));
            if !ty.iter().any(|&v|v==1 || v==2){continue;}
            let position=p(i);
            let prev=if i>start{p(i-1)}else if cyclic{p(end-1)}else{2.*position-p(i+1)};
            let next=if i+1<end{p(i+1)}else if cyclic{p(start)}else{2.*position-p(i-1)};
            let h=handles.map(|a|Vec3::from_array(float(a,i,position.to_array())));
            let changed=crate::dom::grease_pencil_splines::update_bezier_handles(position,Some([prev,next]),ty.map(|v|if v==3{0}else{v}),h,false);
            for j in 0..2{if h[j]!=changed[j]{updates[j].push((i,changed[j].to_array()));}}
        }
        for (name,patches) in ["handle_left","handle_right"].into_iter().zip(updates){
            if !patches.is_empty(){self.gp_patch_samples::<3,12>(drawing,name,FLOAT3,false,[0.;3],&patches)?;}
        }
        Ok(())
    }

    pub fn gp_pen_topology(&mut self,drawing:Handle,curve:usize,at:usize,insert:Option<usize>)->Result<()> {
        self.writable(drawing)?;
        let off=self.gp_offsets(drawing)?;
        let (a,b)=(off[curve],off[curve+1]);
        if at<a || at>b || insert.is_none() && at==b{return Err(ShimError::range("Grease Pencil pen point index"));}
        if insert.is_none() && b-a==1{return self.gp_split_deleted_points(drawing,&[at]);}
        let n=*off.last().unwrap();
        let mut points=Vec::with_capacity(n.saturating_add(1));
        let mut offsets=off.clone();
        for j in 0..=n {
            if j==at && let Some(i)=insert{points.push(i);}
            if j<n && (j!=at || insert.is_some()){points.push(j);}
        }
        for end in offsets.iter_mut().skip(curve+1){
            if insert.is_some(){*end+=1;}else{*end-=1;}
        }
        self.gp_pen_rebuild(drawing, &off, &offsets, &points, None)
    }

    /// Extrude both selected ends of every editable open curve in one drawing rebuild.
    /// Returns the curve index, endpoint side, and point index of the new controls.
    pub fn gp_pen_extrude_topology(&mut self, drawing:Handle, ends:&[(usize,bool,bool)]) -> Result<Vec<(usize,bool,usize)>> {
        self.writable(drawing)?;
        let old = self.gp_offsets(drawing)?;
        let count = old.last().copied().unwrap_or(0);
        let mut offsets = Vec::with_capacity(old.len());
        let mut points = Vec::with_capacity(count + ends.len());
        let mut selected = Vec::with_capacity(ends.len());
        offsets.push(0);
        let mut ends = ends.iter().peekable();
        for (curve, range) in old.windows(2).enumerate() {
            let [start, end] = [range[0], range[1]];
            let (_, first, last) = ends.next_if(|row| row.0 == curve).copied().unwrap_or((curve, false, false));
            if first && end - start > 1 {
                selected.push((curve, true, points.len()));
                points.push(start);
            }
            points.extend(start..end);
            if last && end > start {
                selected.push((curve, false, points.len()));
                points.push(end - 1);
            }
            offsets.push(points.len());
        }
        let source = self.value(drawing)?;
        let types = attribute(source, "curve_type");
        let mut selection = std::array::from_fn(|_| vec![0; points.len()]);
        for &(curve, first, index) in &selected {
            selection[usize::from(!first) + 1][index] = 1;
            selection[0][index] = u8::from(int(types, curve, 0) != 2);
        }
        self.gp_pen_rebuild(drawing, &old, &offsets, &points, Some(selection))?;
        Ok(selected)
    }

    pub fn gp_pen_selection(&mut self, drawing: Handle, point: Option<(usize, [bool; 3])>) -> Result<()> {
        let value = self.value(drawing)?;
        let (count, curves) = gp::counts(value).ok_or_else(|| ShimError::value("invalid drawing counts"))?;
        if count == 0 { return Ok(()); }
        let is_bezier = attribute(value, "curve_type").is_some_and(|types| (0..curves).any(|i| types.int(i) == Some(2)));
        self.writable(drawing)?;
        self.edit(|e| {
            let mut flags = vec![0; count];
            for (i, name) in SELECTION.iter().enumerate().take(if is_bezier { 3 } else { 1 }) {
                if let Some((at, selected)) = point { flags[at] = u8::from(selected[i]); }
                attrs::store(e, drawing.key, gp::GEOMETRY, name, BOOLEAN, POINT, count, &flags)?;
            }
            Ok(())
        })
    }

    fn gp_pen_rebuild(&mut self, drawing: Handle, old: &[usize], offsets: &[usize],
                      points: &[usize], selection: Option<[Vec<u8>;3]>) -> Result<()> {
        let d = drawing.key;
        let old_count = old.last().copied().unwrap_or(0);
        self.edit(|e|{
            let v=e.value(d)?;
            for attr in gp::attributes(v,gp::GEOMETRY).filter(|a|a.domain==POINT && (selection.is_none() || !SELECTION.contains(&a.name))) {
                let width=attr.kind.size().ok_or_else(||ShimError::unsupported("Grease Pencil pen attribute type"))?;
                let mut bytes=Vec::with_capacity(width*points.len());
                for &p in points {
                    let source = attr.element(p).ok_or_else(|| ShimError::value("missing pen point attribute"))?;
                    bytes.extend_from_slice(source);
                }
                attrs::store(e,d,gp::GEOMETRY,attr.name,attr.kind,POINT,points.len(),&bytes)?;
            }
            let groups=grease_pencil_weights::names(v,false);
            if !groups.is_empty() {
                let weights=grease_pencil_weights::read(v,false,old_count,groups.len());
                let weights=points.iter().map(|&p|weights[p].clone()).collect::<Vec<_>>();
                grease_pencil_weights::store(e,d,false,&groups,&weights)?;
            }
            if let Some(selection) = selection {
                for (name, flags) in SELECTION.into_iter().zip(selection) {
                    attrs::store(e, d, gp::GEOMETRY, name, BOOLEAN, POINT, points.len(), &flags)?;
                }
                let open = old.windows(2).zip(offsets.windows(2)).enumerate()
                    .filter(|(_, (a,b))| a[1]-a[0] != b[1]-b[0]).map(|(i,_)| (i,[0])).collect::<Vec<_>>();
                patch(e, d, "cyclic", BOOLEAN, CURVE, old.len().saturating_sub(1), [0], &open)?;
            }
            if let Some(raw) = v.data("geometry.custom_knots") {
                let kinds = attribute(v, "curve_type");
                let modes = attribute(v, "knots_mode");
                let order = attribute(v, "nurbs_order");
                let mut start = 0;
                let mut kept = Vec::new();
                let mut changes = Vec::new();
                for (i, (a,b)) in old.windows(2).zip(offsets.windows(2)).enumerate() {
                    if int(kinds, i, 0) != 3 || int(modes, i, 0) != 4 { continue; }
                    let end = start + (a[1]-a[0]+int(order, i, 4).max(0) as usize)*4;
                    if a[1]-a[0] == b[1]-b[0] {
                        kept.extend_from_slice(raw.get(start..end).ok_or_else(|| ShimError::range("truncated custom Grease Pencil knots"))?);
                    } else {
                        changes.push((i, [u8::from(int(attribute(v,"cyclic"),i,0) == 0)]));
                    }
                    start = end;
                }
                if !changes.is_empty() {
                    patch(e, d, "knots_mode", INT8, CURVE, old.len().saturating_sub(1), [0], &changes)?;
                    let ptr = if kept.is_empty() { 0 } else { e.raw(d.owner, &kept)?.old };
                    e.ptr(d, "geometry.custom_knots", ptr)?;
                    e.int(d, "geometry.custom_knot_num", (kept.len()/4) as i64)?;
                }
            }
            write_offsets(e,d,offsets)
        })
    }

    pub fn gp_patch_samples<const N:usize,const WIDTH:usize>(
        &mut self,drawing:Handle,name:&str,kind:AttrType,curve:bool,default:[f32;N],values:&[(usize,[f32;N])],
    )->Result<()> {
        if values.is_empty() {return Ok(());}
        self.writable(drawing)?;
        let (points,curves)=gp::counts(self.value(drawing)?).ok_or_else(||ShimError::value("invalid Grease Pencil drawing"))?;
        let count=if curve{curves}else{points};
        if values.iter().any(|&(i,_)|i>=count) {return Err(ShimError::range("Grease Pencil paint attribute index"));}
        let values=values.iter().map(|&(i,v)|(i,floats::<N,WIDTH>(v))).collect::<Vec<_>>();
        self.edit(|e|patch(e,drawing.key,name,kind,if curve{CURVE}else{POINT},count,floats::<N,WIDTH>(default),&values))
    }

    pub fn gp_auto_key_draw(&mut self, data: Handle, layer: Handle, scene: Handle, duplicate: bool, select: bool) -> Result<Option<Handle>> {
        let frame=self.value(scene)?.int("r.cfra") as i32;
        self.gp_auto_key_draw_at(data,layer,scene,frame,duplicate,select)
    }

    pub fn gp_auto_key_draw_at(&mut self,data:Handle,layer:Handle,scene:Handle,frame:i32,duplicate:bool,select:bool)->Result<Option<Handle>> {
        let s = self.value(scene)?;
        let settings = s.follow("toolsettings").ok_or_else(|| ShimError::missing("scene tool settings"))?;
        let mut previous = self.gp_frame_at(layer,frame)?;
        if previous != Some(frame) && settings.int("autokey_mode") & 1 != 0 {
            let copy = duplicate || settings.int("gpencil_flags") & 2 != 0;
            if gp::frames(self.value(layer)?).any(|f| f.number == frame && f.index < 0) {
                self.gp_edit_frame(layer,"remove",frame,0,false)?;
            }
            if let Some(prev) = previous.filter(|_| copy) {
                self.gp_edit_frame(layer,"copy",prev,frame,false)?;
            } else {
                self.gp_edit_frame(layer,"new",frame,0,false)?;
            }
            if select {
                let layers = self.gp_nodes(data,None,gp::LAYER)?;
                self.edit(|edit| {
                    for &l in &layers {
                        let mut frames: Vec<_> = gp::frames(edit.value(l.key)?).collect();
                        let mut changed = false;
                        for f in &mut frames {
                            let flag = f.flag & !1 | u32::from(l==layer && f.number==frame);
                            changed |= flag != f.flag;
                            f.flag = flag;
                        }
                        if changed { write_frames(edit,l.key,&frames)?; }
                    }
                    Ok(())
                })?;
            }
            previous = Some(frame);
        }
        if let Some(previous) = previous { self.gp_frame_drawing(layer,previous) } else { Ok(None) }
    }

    pub fn gp_erase_region(&mut self, object: Handle, data: Handle, scene: Handle,
                           mut inside: impl FnMut(Vec3) -> bool) -> Result<()> {
        if let Some(layer) = self.gp_active_node(data,false)? && self.gp_layer_editable(layer)? {
            self.gp_auto_key_draw(data,layer,scene,true,true)?;
        }
        let styles = self.gp_edit_styles(object)?;
        let deformation=self.gp_deformed_positions(object,data,scene)?;
        for (layer,drawing) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let world = self.gp_layer_world(object,layer)?;
            let d = Drawing::new(self,layer,drawing)?;
            let evaluated = self.evaluated_value(drawing)?;
            let pos = attribute(evaluated,"position");
            let mut removed = Vec::new();
            for (c,span) in d.curves() {
                if !d.editable(&styles,c) { continue; }
                let deformed=deformation.get(&drawing.old());
                removed.extend(span.filter(|&p| {
                    let point=deformed.map_or_else(||Vec3::from_array(float(pos,p,[0.;3])),|co|co[p]);
                    inside(world.transform_point3(point))
                }));
            }
            if !removed.is_empty() { self.gp_split_deleted_points(drawing,&removed)?; }
        }
        Ok(())
    }

    /// Rebuild cut curves from intervals in point-index space, retaining the interpolated
    /// intersection points and every point and curve attribute.
    pub fn gp_cut_polylines(&mut self,drawing:Handle,cuts:&[(usize,Vec<[f32;2]>)],keep_caps:bool)->Result<()> {
        self.gp_transfer_stroke_cuts(drawing,cuts,&[],keep_caps)
    }

    pub fn gp_erase_opacity_samples(&mut self,drawing:Handle,cuts:&[OpacityCut],keep_caps:bool)->Result<()> {
        self.gp_transfer_stroke_cuts(drawing,&[],cuts,keep_caps)
    }

    fn gp_transfer_stroke_cuts(&mut self,drawing:Handle,cuts:&[(usize,Vec<[f32;2]>)],
                               opacity_cuts:&[OpacityCut],keep_caps:bool)->Result<()> {
        if cuts.is_empty() && opacity_cuts.is_empty(){return Ok(());}
        self.writable(drawing)?;
        self.edit(|e|{
            let d=drawing.key;
            let v=e.value(d)?;
            let offsets=gp::offsets(v).ok_or_else(||ShimError::value("invalid stroke offsets"))?;
            let cyclic=attribute(v,"cyclic");
            let kinds=attribute(v,"curve_type");
            let modes=attribute(v,"knots_mode");
            let mut curves=Vec::new();
            let mut samples=Vec::new();
            let mut ends=vec![0];
            let mut cycles=Vec::new();
            let mut caps=Vec::new();
            let mut cuts=cuts.iter().peekable();
            let mut opacity_cuts=opacity_cuts.iter().peekable();
            let mut patched_opacity=Vec::new();
            for (i,row) in offsets.windows(2).enumerate(){
                let a=row[0];let b=row[1];let n=b-a;
                let cycle=int(cyclic,i,0)!=0;
                let closed_len=(if cycle{n}else{n.saturating_sub(1)}) as f32;
                let append=|samples:&mut Vec<(usize,usize,f32)>,x:f32|{
                    let j=x.floor() as usize;
                    let first=a+j%n;
                    let second=if cycle{a+(j+1)%n}else{(first+1).min(b-1)};
                    samples.push((first,second,x.fract()));
                };
                if let Some((_,parts))=opacity_cuts.next_if(|p|p.0==i){
                    if !parts.is_empty() && int(kinds,i,0)==3 && int(modes,i,0)==4{
                        return Err(ShimError::unsupported("opacity sampling on custom NURBS knots"));
                    }
                    for (closed,points) in parts{
                        let Some((&first,&last))=points.first().zip(points.last()) else{continue;};
                        for &(x,opacity) in points {
                            patched_opacity.push((samples.len(),opacity));
                            append(&mut samples,x);
                        }
                        curves.push(i);cycles.push(u8::from(*closed));ends.push(samples.len());
                        caps.push((!*closed && (cycle || first.0!=0.),!*closed && (cycle || last.0!=closed_len)));
                    }
                }else if let Some((_,parts))=cuts.next_if(|p|p.0==i) {
                    if !parts.is_empty() && int(kinds,i,0)==3 && int(modes,i,0)==4 {
                        return Err(ShimError::unsupported("stroke intersections on custom NURBS knots"));
                    }
                    if n==0{continue;}
                    for &[lo,hi] in parts {
                        if hi<lo {continue;}
                        append(&mut samples,lo);
                        for p in (lo.floor() as usize+1)..hi.ceil() as usize {append(&mut samples,p as f32);}
                        if hi!=lo{append(&mut samples,hi);}
                        curves.push(i);cycles.push(0);ends.push(samples.len());
                        caps.push((lo!=0. || cycle,hi!=closed_len || cycle));
                    }
                }else{
                    samples.extend((a..b).map(|p|(p,p,0.)));
                    curves.push(i);cycles.push(u8::from(cycle));ends.push(samples.len());caps.push((false,false));
                }
            }
            if samples.len()>gp::MAX_POINTS || curves.len()>gp::MAX_RECORDS{return Err(ShimError::range("cut drawing size"));}
            if curves.is_empty(){
                attrs::remove_matching(e,d,gp::GEOMETRY,|_|true)?;
                discard_deform(e,d)?;
                if v.ptr("geometry.custom_knots")!=0 {
                    e.ptr(d,"geometry.custom_knots",0)?;
                    e.int(d,"geometry.custom_knot_num",0)?;
                }
                return write_offsets(e,d,&ends);
            }
            if let Some(raw)=v.data("geometry.custom_knots") {
                let order=attribute(v,"nurbs_order");
                let mut begin=0;
                let mut bytes=Vec::new();
                for (i,r) in offsets.windows(2).enumerate() {
                    if int(kinds,i,0)!=3 || int(modes,i,0)!=4 {continue;}
                    let end=begin+(r[1]-r[0]+int(order,i,4).max(0) as usize)*4;
                    if curves.binary_search(&i).is_ok() {
                        bytes.extend_from_slice(raw.get(begin..end).ok_or_else(||ShimError::range("truncated custom Grease Pencil knots"))?);
                    }
                    begin=end;
                }
                let ptr=if bytes.is_empty(){0}else{e.raw(d.owner,&bytes)?.old};
                e.ptr(d,"geometry.custom_knots",ptr)?;
                e.int(d,"geometry.custom_knot_num",(bytes.len()/4) as i64)?;
            }
            attrs::copy_map(e,v,d,gp::GEOMETRY,|attr|{
                let width=attr.kind.size().ok_or_else(||ShimError::unsupported("cut stroke attribute type"))?;
                let elem=|i|attr.element(i).ok_or_else(||ShimError::value("truncated stroke attribute"));
                let count=if attr.domain==CURVE{curves.len()}else{samples.len()};
                let mut bytes=Vec::with_capacity(count*width);
                if attr.domain==CURVE {
                    for (j,&i) in curves.iter().enumerate() {
                        let cut=match attr.name{"start_cap"=>caps[j].0,"end_cap"=>caps[j].1,_=>false};
                        if cut && !keep_caps && width==1{bytes.push(1);}else{bytes.extend_from_slice(elem(i)?);}
                    }
                }else if attr.domain==POINT {
                    for &(a,b,t) in &samples {
                        let l=elem(a)?;
                        if t==0. || !attr.kind.floats(){bytes.extend_from_slice(if t<=0.5{l}else{elem(b)?});continue;}
                        let r=elem(b)?;
                        for (&a,&b) in l.as_chunks::<4>().0.iter().zip(r.as_chunks::<4>().0){
                            let endian=attr.record.header().endian;
                            let a=f32::from_bits(endian.u32(a));
                            let b=f32::from_bits(endian.u32(b));
                            bytes.extend((a+(b-a)*t).to_le_bytes());
                        }
                    }
                }else{return Err(ShimError::unsupported("cut stroke attribute domain"));}
                Ok(Some((count,bytes)))
            })?;
            attrs::store(e,d,gp::GEOMETRY,"cyclic",BOOLEAN,CURVE,curves.len(),&cycles)?;
            if !patched_opacity.is_empty(){
                let attr=attribute(v,"opacity");
                let mut index=patched_opacity.into_iter().peekable();
                let bytes=samples.iter().enumerate().flat_map(|(i,&(a,b,t))|{
                    if let Some((_,value))=index.next_if(|p|p.0==i){value.to_le_bytes()}
                    else{
                        let x=float(attr,a,[1.])[0];
                        (x+(float(attr,b,[1.])[0]-x)*t).to_le_bytes()
                    }
                }).collect::<Vec<_>>();
                attrs::store(e,d,gp::GEOMETRY,"opacity",FLOAT,POINT,samples.len(),&bytes)?;
            }
            if !keep_caps {
                for (name,index) in [("start_cap",0),("end_cap",1)] {
                    if attribute(v,name).is_none(){
                        let column=caps.iter().map(|&(a,b)|u8::from(if index==0{a}else{b})).collect::<Vec<_>>();
                        if column.contains(&1){attrs::store(e,d,gp::GEOMETRY,name,INT8,CURVE,curves.len(),&column)?;}
                    }
                }
            }
            let groups=grease_pencil_weights::names(v,false);
            if !groups.is_empty(){
                let weights=grease_pencil_weights::read(v,false,*offsets.last().unwrap_or(&0),groups.len());
                let rows=samples.iter().map(|&(a,b,t)|if t==0. {weights[a].clone()}else{
                    let mut merged=std::collections::BTreeMap::<usize,f32>::new();
                    for (row,mul) in [(&weights[a],1.-t),(&weights[b],t)] {
                        for &(g,w) in row{*merged.entry(g).or_default()+=w*mul;}
                    }
                    merged.into_iter().collect()
                }).collect::<Vec<_>>();
                grease_pencil_weights::store(e,d,false,&groups,&rows)?;
            }
            write_offsets(e,d,&ends)
        })
    }

    pub fn gp_split_deleted_points(&mut self, drawing: Handle, removed: &[usize]) -> Result<()> {
        self.writable(drawing)?;
        self.edit(|e| {
            let v = e.value(drawing.key)?;
            let old = gp::offsets(v).ok_or_else(|| ShimError::value("invalid drawing offsets"))?;
            let cyclic = attribute(v,"cyclic");
            let fill = attribute(v,"fill_id");
            let mut points = Vec::with_capacity(old.last().unwrap()-removed.len());
            let mut curves = Vec::new();
            let mut new_offsets = vec![0];
            let mut new_cyclic = Vec::new();
            let mut discard = removed.iter().copied().peekable();
            let mut extra_fill = Vec::new();
            let mut fills = Vec::new();
            for (c,w) in old.windows(2).enumerate() {
                let (a,b)=(w[0],w[1]);
                let mut runs = Vec::new();
                let mut start = a;
                while discard.peek().is_some_and(|&p|p<b) {
                    let end=discard.next().unwrap();
                    if start<end { runs.push(start..end); }
                    start=end+1;
                }
                if start<b { runs.push(start..b); }
                if runs.is_empty() { continue; }
                let was_cyclic=int(cyclic,c,0)!=0;
                let both = was_cyclic && runs[0].start==a && runs.last().unwrap().end==b;
                let join=both && runs.len()>1;
                let preserve_cycle=both && !join;
                let f=int(fill,c,0);
                for (i,r) in runs.iter().enumerate().skip(usize::from(join)) {
                    points.extend(r.clone().map(Some));
                    if join && i+1==runs.len() { points.extend(runs[0].clone().map(Some)); }
                    new_offsets.push(points.len());
                    curves.push(Some(c));
                    new_cyclic.push(u8::from(preserve_cycle));
                    if f!=0 && i>usize::from(join) { extra_fill.push(fills.len()); }
                    fills.push(f);
                }
            }
            if curves.len() > gp::MAX_RECORDS { return Err(ShimError::range("split curve budget")); }
            if !extra_fill.is_empty() {
                let mut next = fills.iter().copied().max().unwrap_or(0).max(0);
                for i in extra_fill {
                    next=next.checked_add(1).ok_or_else(|| ShimError::range("fill ID overflow"))?;
                    fills[i]=next;
                }
            }
            let d=drawing.key;
            if points.is_empty() {
                attrs::remove_matching(e,d,gp::GEOMETRY,|_|true)?;
            } else {
                attrs::remap(e,d,gp::GEOMETRY,&[(POINT,&points),(CURVE,&curves)])?;
                attrs::store(e,d,gp::GEOMETRY,"cyclic",BOOLEAN,CURVE,curves.len(),&new_cyclic)?;
                if fill.is_some() {
                    let bytes: Vec<_> = fills.into_iter().flat_map(i32::to_le_bytes).collect();
                    attrs::store(e,d,gp::GEOMETRY,"fill_id",INT,CURVE,curves.len(),&bytes)?;
                }
                if v.ptr("geometry.custom_knots")!=0 && let Some(a)=attribute(v,"knots_mode") {
                    let modes:Vec<_>=curves.iter().map(|i| match int(Some(a),i.unwrap(),0) { 4=>0, n=>n as u8 }).collect();
                    attrs::store(e,d,gp::GEOMETRY,"knots_mode",INT8,CURVE,curves.len(),&modes)?;
                }
            }
            if v.field("geometry.custom_knots").is_some() { e.ptr(d,"geometry.custom_knots",0)?; }
            let groups = grease_pencil_weights::names(v,false);
            if !groups.is_empty() {
                let weights = grease_pencil_weights::read(v,false,*old.last().unwrap(),groups.len());
                let new:Vec<_>=points.iter().map(|&i|weights[i.unwrap()].clone()).collect();
                grease_pencil_weights::store(e,d,false,&groups,&new)?;
            }
            write_offsets(e,d,&new_offsets)
        })
    }

    pub fn gp_layer_world(&self, object: Handle, layer: Handle) -> Result<Mat4> {
        let l = self.evaluated_value(layer)?;
        let local = crate::dom::render::grease_pencil::record_transform(l,"translation","rotation","scale");
        if l.ptr("parent") == 0 {
            return Ok(Mat4::from_cols_array(&self.object_world_matrix(object)?) * local);
        }
        let parent = self.handle(Key::id(l.ptr("parent")))?;
        let bone_name = l.string("parsubstr");
        let bone = if bone_name.is_empty() { Mat4::IDENTITY } else {
            let pose = self.evaluated_value(parent)?.follow("pose")
                .ok_or_else(|| ShimError::missing("layer parent pose"))?;
            let channel = pose.list("chanbase").find(|c| c.string("name") == bone_name)
                .ok_or_else(|| ShimError::missing("layer parent pose bone"))?;
            Mat4::from_cols_array(&channel.floats("pose_mat"))
        };
        Ok(Mat4::from_cols_array(&self.object_world_matrix(parent)?) * bone
            * Mat4::from_cols_array(&l.floats("parentinv")) * local)
    }


    pub fn gp_insert_stroke_columns(&mut self, drawing: Handle, n: usize, back: bool,
                                    columns: &[(&str, AttrType, u8, usize, Vec<u8>)]) -> Result<()> {
        let columns = columns.iter().map(|(name, kind, domain, count, data)|
            (*name, *kind, *domain, *count, data.as_slice())).collect::<Vec<_>>();
        self.gp_insert_stroke(drawing, n, back, &columns, StrokeExtras::default())
    }

    fn gp_insert_stroke(&mut self, drawing: Handle, n: usize, back: bool,
                        columns: &[StrokeColumn<'_>], extras: StrokeExtras<'_>) -> Result<()> {
        self.writable(drawing)?;
        self.edit(|e| {
            let v = e.value(drawing.key)?;
            let (old_points, old_curves) = gp::counts(v).ok_or_else(|| ShimError::value("invalid Grease Pencil drawing"))?;
            if n==0 || n>gp::MAX_POINTS-old_points || old_curves>=gp::MAX_RECORDS {
                return Err(ShimError::range("Grease Pencil drawing size"));
            }
            let mut all = Vec::new();
            let mut seen = HashSet::new();
            for (row, a) in gp::attributes(v, gp::GEOMETRY).enumerate() {
                if !matches!(a.domain,POINT|CURVE) { return Err(ShimError::unsupported("non-stroke Grease Pencil attribute domain")); }
                let count = if a.domain==POINT { old_points } else { old_curves };
                let added = if a.domain==POINT { n } else { 1 };
                let width = a.kind.size().ok_or_else(||ShimError::unsupported("stroke attribute type"))?;
                let default;
                let values = if let Some(&(_, ty, domain, n, values)) = columns.iter().find(|c| c.0 == a.name) {
                    if ty != a.kind || domain != a.domain || n != added || values.len() != width * added {
                        return Err(ShimError::value("stroke attribute schema mismatch"));
                    }
                    values
                } else {
                    default = vec![0; width * added];
                    &default
                };
                seen.insert(a.name);
                if !back {
                    let mut payload = if count == 0 {
                        BlockPayload::zeroed(0)
                    } else if !a.single() {
                        a.data().and_then(|d| e.file.shared_local_payload(drawing.owner(), d.ptr("data")))
                            .or_else(|| a.bytes().and_then(|v| v.get(..count * width)).map(|v| v.to_vec().into()))
                            .ok_or_else(|| ShimError::value("truncated stroke attribute"))?
                    } else {
                        let val = a.element(0).ok_or_else(|| ShimError::value("empty stroke attribute"))?;
                        if val.iter().all(|&b| b == 0) { BlockPayload::zeroed(count * width) }
                        else { val.repeat(count).into() }
                    };
                    payload.append_column(count * width, values, 4)
                        .ok_or_else(|| ShimError::range("stroke attribute size"))?;
                    attrs::store_appended(e, drawing.key, gp::GEOMETRY, Some((row, a)),
                        a.name, a.kind, a.domain, count + added, payload)?;
                } else {
                    let mut bytes = Vec::with_capacity((count + added) * width);
                    bytes.extend_from_slice(values);
                    if !a.single() {
                        bytes.extend_from_slice(a.bytes().and_then(|v| v.get(..count * width))
                            .ok_or_else(|| ShimError::value("truncated stroke attribute"))?);
                    } else {
                        let val = a.element(0).ok_or_else(|| ShimError::value("empty stroke attribute"))?;
                        bytes.extend(val.iter().cycle().copied().take(count * width));
                    }
                    all.push((a.name, a.kind, a.domain, count + added, bytes));
                }
            }
            for (name,ty,domain,added,values) in columns {
                if seen.contains(name) { continue; }
                let count = if *domain==POINT { old_points } else { old_curves };
                let width = ty.size().ok_or_else(||ShimError::unsupported("stroke attribute type"))?;
                if values.len()!=width*added || *added!=if *domain==POINT { n } else { 1 } {
                    return Err(ShimError::value("invalid stroke attribute data"));
                }
                let old = match *name {
                    "radius" => 0.01f32.to_le_bytes().to_vec(),
                    "opacity" | "fill_opacity" | "u_scale" | "aspect_ratio" => 1f32.to_le_bytes().to_vec(),
                    "uv_scale" => [1f32.to_le_bytes();2].concat(),
                    _ => vec![0;width],
                };
                if back {
                    let mut bytes = Vec::with_capacity(width * (count + added));
                    bytes.extend_from_slice(values);
                    bytes.extend(old.into_iter().cycle().take(width * count));
                    all.push((*name, *ty, *domain, count + added, bytes));
                } else {
                    let mut payload = if old.iter().all(|&b| b == 0) { BlockPayload::zeroed(count * width) }
                        else { old.repeat(count).into() };
                    payload.append_column(count * width, values, 4)
                        .ok_or_else(|| ShimError::range("stroke attribute size"))?;
                    attrs::store_appended(e, drawing.key, gp::GEOMETRY, None, name,
                        *ty, *domain, count + added, payload)?;
                }
            }
            let mut groups = grease_pencil_weights::names(v, false);
            if !groups.is_empty() || !extras.groups.is_empty() {
                let mut weights = grease_pencil_weights::read(v, false, old_points, groups.len());
                let map = extras.groups.iter().map(|name| groups.iter().position(|&g| g == name.as_str())
                    .unwrap_or_else(|| { groups.push(name.as_str()); groups.len() - 1 }))
                    .collect::<Vec<_>>();
                let added = (0..n).map(|i| extras.weights.get(i).into_iter().flatten()
                    .map(|&(g, w)| (map[g], w)).collect::<Vec<_>>());
                if back { weights.splice(0..0, added); }
                else { weights.extend(added); }
                grease_pencil_weights::store(e, drawing.key, false, &groups, &weights)?;
            }
            if !extras.knots.is_empty() {
                let len = v.int("geometry.custom_knot_num").max(0) as usize * 4;
                let old = v.data("geometry.custom_knots").unwrap_or_default().get(..len)
                    .ok_or_else(|| ShimError::range("truncated custom NURBS knot vector"))?;
                let (a, b) = if back { (extras.knots, old) } else { (old, extras.knots) };
                let knots = e.raw(drawing.owner(), &[a, b].concat())?;
                e.ptr(drawing.key, "geometry.custom_knots", knots.old)?;
                e.int(drawing.key, "geometry.custom_knot_num", ((a.len() + b.len()) / 4) as i64)?;
            }
            if back {
                let mut offsets = gp::offsets(v).ok_or_else(|| ShimError::value("invalid drawing offsets"))?;
                for offset in &mut offsets { *offset += n; }
                offsets.insert(0, 0);
                write_offsets(e, drawing.key, &offsets)?;
                attrs::store_columns(e, drawing.key, gp::GEOMETRY, &all)
            } else {
                let mut offsets = if old_curves == 0 { BlockPayload::zeroed(4) } else {
                    e.file.shared_local_payload(drawing.owner(), v.ptr("geometry.curve_offsets"))
                        .ok_or_else(|| ShimError::missing("Grease Pencil curve offsets"))?
                };
                offsets.append_column((old_curves + 1) * 4, &((old_points + n) as u32).to_le_bytes(), 4)
                    .ok_or_else(|| ShimError::range("Grease Pencil curve offsets"))?;
                let ptr = e.add_shared_data(drawing.owner(), 0, 1, offsets)?.old;
                e.ptr(drawing.key, "geometry.curve_offsets", ptr)?;
                e.int(drawing.key, "geometry.point_size", (old_points + n) as i64)?;
                e.int(drawing.key, "geometry.curve_size", (old_curves + 1) as i64)
            }
        })
    }

    pub fn gp_convert_drawn_stroke(&mut self,drawing:Handle,back:bool,kind:i64,threshold:f32)->Result<()> {
        if kind==1{return Ok(());}
        let n=self.gp_offsets(drawing)?.len()-1;
        if n==0{return Ok(());}
        let curve=Some(if back{0}else{n-1});
        let name=match kind {
            0=>"CATMULL_ROM",
            2=>"BEZIER",
            3=>"NURBS",
            _=>return Err(ShimError::value("invalid brush stroke curve type")),
        };
        if kind==0 {
            let k=json!({"type":"BEZIER","threshold":threshold});
            self.gp_change_curve_type_at(drawing,k.as_object().unwrap(),true,curve)?;
        }
        let k=json!({"type":name,"threshold":threshold});
        self.gp_change_curve_type_at(drawing,k.as_object().unwrap(),kind!=0,curve)
    }

    pub fn gp_append_drawn_stroke_to_selected_frames(&mut self,data:Handle,scene:Handle,drawing:Handle,back:bool)->Result<()> {
        let scene = self.value(scene)?;
        let frame = scene.int("r.cfra") as i32;
        if !scene.follow("toolsettings").is_some_and(|t| t.int("gpencil_flags") & 1 != 0) {
            return Ok(());
        }
        let mut targets = Vec::new();
        for layer in self.gp_nodes(data, None, gp::LAYER)? {
            if !self.gp_layer_editable(layer)? { continue; }
            // The current exposure is not copied separately. A selected held key has
            // its own frame number and remains eligible, including a drawing instance.
            for f in gp::frames(self.value(layer)?).filter(|f| f.index >= 0 && f.number != frame && f.flag & 1 != 0) {
                if let Some(target) = self.gp_frame_drawing(layer, f.number)? {
                    targets.push(target);
                }
            }
        }
        if targets.is_empty(){return Ok(());}
        let source=self.value(drawing)?;
        let offsets=gp::offsets(source).ok_or_else(||ShimError::value("invalid drawing offsets"))?;
        if offsets.len()<=1{return Ok(());}
        let curve=if back{0}else{offsets.len()-2};
        let span=offsets[curve]..offsets[curve+1];
        let n=span.len();
        let filled = int(attribute(source, "fill_id"), curve, 0) != 0;
        let names = grease_pencil_weights::names(source, false);
        let weights = if names.is_empty() { Vec::new() } else {
            grease_pencil_weights::read_range(source, false, span.clone(), names.len())
        };
        let names = names.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let types = attribute(source, "curve_type");
        let modes = attribute(source, "knots_mode");
        let orders = attribute(source, "nurbs_order");
        let width = |i: usize| {
            if int(types, i, 0) == 3 && int(modes, i, 0) == 4 {
                (offsets[i+1] - offsets[i] + int(orders, i, 4).max(0) as usize) * 4
            } else { 0 }
        };
        let knots = if width(curve) == 0 { Vec::new() } else {
            let start = (0..curve).map(width).sum::<usize>();
            source.data("geometry.custom_knots").unwrap_or_default().get(start..start + width(curve))
                .ok_or_else(|| ShimError::range("truncated custom NURBS knot vector"))?.to_vec()
        };
        let attributes=gp::attributes(source,gp::GEOMETRY)
            .filter(|a| !SELECTION.contains(&a.name) && a.name != "fill_id").map(|a|{
            let range=if a.domain==POINT{span.clone()}else{curve..curve+1};
            let width=a.kind.size().ok_or_else(||ShimError::unsupported("stroke attribute type"))?;
            let mut bytes=Vec::with_capacity(width*range.len());
            let count=range.len();
            for i in range {
                bytes.extend_from_slice(a.element(i).ok_or_else(||ShimError::range("truncated stroke attribute"))?);
            }
            Ok((a.name.to_owned(),a.kind,a.domain,count,bytes))
        }).collect::<Result<Vec<_>>>()?;
        let selection_data = vec![0; n];
        for target in targets {
            let current = self.value(target)?;
            let selection = attribute(current, ".selection").map_or(POINT, |a| a.domain);
            let count = if selection == POINT { n } else { 1 };
            let mut columns = attributes.iter().map(|(name, ty, domain, count, bytes)|
                (name.as_str(), *ty, *domain, *count, bytes.as_slice())).collect::<Vec<_>>();
            columns.push((".selection", BOOLEAN, selection, count, &selection_data[..count]));
            let fill_bytes;
            if filled {
                let fill = attribute(current, "fill_id");
                let count = gp::counts(current).ok_or_else(|| ShimError::value("invalid Grease Pencil drawing"))?.1;
                let next = (0..count).filter_map(|c| fill.and_then(|a| a.int(c))).max().unwrap_or(0).max(0)
                    .checked_add(1).ok_or_else(|| ShimError::range("fill ID overflow"))?;
                fill_bytes = next.to_le_bytes();
                columns.push(("fill_id", INT, CURVE, 1, &fill_bytes));
            }
            self.gp_insert_stroke(target, n, back, &columns, StrokeExtras {
                groups: &names, weights: &weights, knots: &knots,
            })?;
        }
        Ok(())
    }

    pub fn gp_init_drawing_columns(&mut self, drawing: Handle, offsets: &[usize],
                                   columns: &[(&str, AttrType, u8, usize, Vec<u8>)]) -> Result<()> {
        let value = expected(self,drawing,gp::DRAWING)?;
        if gp::counts(value) != Some((0,0)) || offsets.first() != Some(&0)
            || offsets.len() > gp::MAX_RECORDS + 1
            || offsets.last().is_none_or(|&n| n > gp::MAX_POINTS)
            || offsets.windows(2).any(|v| v[0] >= v[1])
        {
            return Err(ShimError::value("invalid new Grease Pencil drawing"));
        }
        for &(_,ty,domain,count,ref data) in columns {
            let expected = if domain == POINT { *offsets.last().unwrap() } else { offsets.len()-1 };
            if count != expected || ty.size().and_then(|w| w.checked_mul(count)) != Some(data.len()) {
                return Err(ShimError::value("invalid Grease Pencil attribute column"));
            }
        }
        self.writable(drawing)?;
        self.edit(|e| {
            write_offsets(e,drawing.key,offsets)?;
            attrs::store_columns(e,drawing.key,gp::GEOMETRY,columns)
        })
    }

    pub fn gp_edit_drawings(&self, data: Handle, scene: Handle, scope: &str) -> Result<Vec<(Handle, Handle)>> {
        let scene = self.value(scene)?;
        let frame = scene.int("r.cfra") as i32;
        let multi = scene.follow("toolsettings").is_some_and(|t| t.int("gpencil_flags") & 1 != 0);
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for layer in self.gp_nodes(data, None, gp::LAYER)? {
            if scope == "EDIT" && !self.gp_layer_editable(layer)? { continue; }
            let value = self.value(layer)?;
            let active = gp::frame_at(value, frame).map(|f| f.number);
            for f in gp::frames(value).filter(|f| f.index >= 0 && (scope == "ALL_FRAMES"
                || Some(f.number) == active || scope == "EDIT" && multi && f.flag & 1 != 0))
            {
                if seen.insert(f.index) && let Some(drawing) = self.gp_frame_drawing(layer, f.number)? {
                    result.push((layer, drawing));
                }
            }
        }
        Ok(result)
    }

    fn gp_edit_styles(&self, object: Handle) -> Result<Vec<i64>> {
        self.material_slots(object)?.into_iter().map(|m| {
            m.map_or(Ok(0), |h| Ok(self.value(h)?.follow("gp_style").map_or(0, |s| s.int("flag"))))
        }).collect()
    }

    pub fn gp_remove_breakdowns(&mut self, layer: Handle, frame: i32) -> Result<bool> {
        let value = self.value(layer)?;
        let Some(current) = gp::frame_at(value, frame).filter(|f| f.kind == 2) else { return Ok(false); };
        let mut frames: Vec<_> = gp::frames(value).collect();
        let i = frames.binary_search_by_key(&current.number, |f| f.number).map_err(|_| ShimError::missing("breakdown frame"))?;
        let first = frames[..i].iter().rposition(|f| f.index >= 0 && f.kind != 2).map_or(0, |p| p + 1);
        let last = i + 1 + frames[i + 1..].iter().take_while(|f| f.index < 0 || f.kind == 2).count();
        let mut n = 0;
        frames.retain(|f| { let keep = n < first || n >= last || f.index < 0; n += 1; keep });
        self.writable(layer)?;
        self.edit(|e| write_frames(e, layer.key, &frames))?;
        Ok(true)
    }

    pub fn gp_material_controls(&mut self, object: Handle, data: Handle, scene: Handle, action: &str, option: bool) -> Result<bool> {
        let slots = self.material_slots(object)?;
        let active_index = (self.value(object)?.int("actcol") - 1) as usize;
        let active = slots.get(active_index).copied().flatten();
        let mask = LOCK | if option { HIDE } else { 0 };
        let flags = self.gp_edit_styles(object)?;
        let used = match action {
            "unused" => {
                let mut used = vec![false; slots.len()];
                let data = self.value(data)?;
                for addr in data.pointers("drawing_array").take(data.int("drawing_array_size").max(0) as usize) {
                    let Some(v) = data.get(addr).filter(|v| v.ty() == gp::DRAWING) else { continue; };
                    let a = attribute(v, "material_index");
                    for c in 0..gp::counts(v).map_or(0, |(_,c)| c) {
                        if let Some(used) = used.get_mut(int(a, c, 0) as usize) { *used = true; }
                    }
                }
                used
            }
            "unselected" => {
                let mut used = vec![false; slots.len()];
                for (layer, d) in self.gp_edit_drawings(data, scene, "EDIT")? {
                    let view = Drawing::new(self, layer, d)?;
                    let picked = view.picked(&flags);
                    if picked.is_empty() { return Ok(false); }
                    for c in picked {
                        if let Some(used) = used.get_mut(view.material(c) as usize) { *used = true; }
                    }
                }
                used
            }
            _ => Vec::new(),
        };
        if action == "isolate" && active.is_none() { return Ok(false); }
        let isolate = action == "isolate" && slots.iter().zip(&flags)
            .any(|(&m, &f)| m.is_some() && m != active && f & mask == 0);
        let mut changes = Vec::new();
        for (i, material) in slots.into_iter().enumerate() {
            let Some(h) = material else { continue; };
            let Some(style) = self.value(h)?.follow("gp_style") else { continue; };
            let f = flags[i];
            let new = match action {
                "reveal" => f & !HIDE,
                "hide" if (i == active_index) != option => f | HIDE,
                "lock" => f | LOCK,
                "unlock" => f & !LOCK,
                "unused" if !used[i] => f | HIDE | LOCK,
                "unselected" if !used[i] => f | LOCK,
                "isolate" if !isolate => f & !mask,
                "isolate" if Some(h) != active => f | mask,
                _ => f,
            };
            if f != new {
                self.writable(h)?;
                changes.push((Key::data(h.old(), style.old()), new));
            }
        }
        if !changes.is_empty() { self.edit(|e| {
            for (key, value) in changes { e.int(key, "flag", value)?; }
            Ok(())
        })?; }
        Ok(true)
    }

    pub fn gp_copy_materials(&mut self, source: Handle, objects: &[Handle], only_active: bool) -> Result<bool> {
        let slots = self.material_slots(source)?;
        let active = (self.value(source)?.int("actcol") - 1) as usize;
        let Some(active) = slots.get(active).copied().flatten() else { return Ok(false); };
        for &object in objects {
            if object == source || self.value(object)?.int("type") != 30 { continue; }
            let Some(data) = self.ptr(object,"data")? else { continue; };
            let mut existing: HashSet<_> = self.material_slots(object)?.into_iter().flatten().collect();
            let add: Vec<_> = slots.iter().flatten().copied()
                .filter(|&m| (!only_active || m == active) && existing.insert(m)).collect();
            self.gp_append_materials(data, &add)?;
        }
        Ok(true)
    }

    pub fn gp_append_materials(&mut self,data:Handle,add:&[Handle])->Result<()> {
        self.gp_append_slot_table(data,add,None,false)
    }

    pub fn gp_append_object_materials(&mut self,object:Handle,data:Handle,add:&[Handle],active:bool)->Result<()> {
        let linked=self.document().ids("USER").next().is_some_and(|u|u.int("flag")&(1<<8)!=0);
        self.gp_append_slot_table(data,add,Some(object),linked)?;
        if active && !add.is_empty() {
            let last=self.gp_materials(data)?.len()-1;
            self.gp_object_material_slot(object,last)?;
        }
        Ok(())
    }

    fn gp_append_slot_table(&mut self,data:Handle,add:&[Handle],object:Option<Handle>,linked:bool)->Result<()> {
        if add.is_empty() { return Ok(()); }
        self.writable(data)?;
        let mut table: Vec<_> = self.gp_materials(data)?.into_iter().map(|m| m.map_or(0, Handle::old)).collect();
        let original = table.len();
        table.extend(add.iter().map(|m|if linked {0}else{m.old()}));
        if table.len() > i16::MAX as usize { return Err(ShimError::range("too many material slots")); }
        self.edit(|e| {
            let addr = address_array(e,data.old(),&table)?;
            e.ptr(data.key,"material_array",addr)?;
            e.int(data.key,"material_array_size",table.len() as i64)?;
            for &m in add { e.int(m.key,"id.us",e.value(m.key)?.int("id.us") + 1)?; }
            for addr in e.file.object_data_users(data.old()) {
                let key = Key::id(addr);
                let ob = e.value(key)?;
                let own=linked && object.is_some_and(|ob|ob.old()==addr);
                if own || ob.ptr("mat")!=0 {
                    let mut pointers:Vec<_>=ob.pointers("mat").take(original).collect();
                    pointers.resize(original,0);
                    if own {pointers.extend(add.iter().map(|m|m.old()));}else{pointers.resize(table.len(),0);}
                    let ptr = address_array(e,addr,&pointers)?;
                    e.ptr(key,"mat",ptr)?;
                }
                if own || ob.ptr("matbits")!=0 {
                    let mut bits=ob.data("matbits").map_or_else(Vec::new,|b|b[..b.len().min(original)].to_vec());
                    bits.resize(original,0);
                    bits.resize(table.len(),u8::from(own));
                    let ptr = e.raw(addr,&bits)?.old;
                    e.ptr(key,"matbits",ptr)?;
                }
                e.int(key,"totcol",table.len() as i64)?;
                if ob.int("actcol") < 1 { e.int(key,"actcol",1)?; }
            }
            Ok(())
        })
    }

    pub fn gp_primitive_brush(&mut self,brush:Handle,diameter:Option<i32>,strength:Option<f32>)->Result<()> {
        self.writable(brush)?;
        let b=expected(self,brush,"Brush")?;
        let physical=b.float("unprojected_size");
        let prior=b.int("size").max(1) as f32;
        self.edit(|e| {
            if let Some(n)=diameter {
                e.int(brush.key,"size",i64::from(n))?;
                e.floats(brush.key,"unprojected_size",&[physical*n as f32/prior])?;
            }
            if let Some(alpha)=strength {e.floats(brush.key,"alpha",&[alpha])?;}
            Ok(())
        })
    }

    pub fn gp_toggle_weight_direction(&mut self, brush: Handle) -> Result<()> {
        let flags = expected(self,brush,"Brush")?.int("flag");
        self.writable(brush)?;
        self.edit(|e| e.int(brush.key,"flag",flags ^ (1 << 9)))
    }

    pub fn gp_stroke_material(&mut self, object: Handle, data: Handle, scene: Handle, action: &str, slot: i32, deselect: bool) -> Result<bool> {
        let styles = self.gp_edit_styles(object)?;
        if slot < 0 && action != "active" || styles.is_empty() && action == "active" { return Ok(false); }
        let settings = self.value(scene)?.follow("toolsettings");
        let mode = self.value(object)?.int("mode");
        let domain = if settings.is_some_and(|v| {
            if mode & 2048 != 0 { v.int("gpencil_selectmode_vertex") & 2 != 0 }
            else if mode & 512 != 0 { v.int("gpencil_selectmode_sculpt") & 2 != 0 }
            else { v.int("gpencil_selectmode_edit") == 1 }
        }) { CURVE } else { POINT };
        for (layer, d) in self.gp_edit_drawings(data, scene, "EDIT")? {
            let view = Drawing::new(self, layer, d)?;
            match action {
                "select" => {
                    if styles.get(slot as usize).is_some_and(|f| f & (LOCK | HIDE) != 0) { continue; }
                    let mut changes = Vec::new();
                    let bezier = view.attr("curve_type");
                    for name in SELECTION {
                        if name != SELECTION[0] && !(0..view.count(CURVE)).any(|c| int(bezier,c,0) == 2) { break; }
                        let old = view.attr(name);
                        let mut bytes = Vec::with_capacity(view.count(domain));
                        let mut changed = old.is_some_and(|a| a.domain != domain || a.kind != BOOLEAN);
                        for (c, p) in view.curves() {
                            let matching = view.material(c) == slot;
                            if domain == CURVE {
                                let prior = p.clone().any(|i| gp_point_selection(old,c,i));
                                let value = if matching { !deselect } else { prior };
                                changed |= value != prior;
                                bytes.push(u8::from(value));
                            } else {
                                for i in p {
                                    let prior = gp_point_selection(old,c,i);
                                    let value = if matching { !deselect } else { prior };
                                    changed |= value != prior;
                                    bytes.push(u8::from(value));
                                }
                            }
                        }
                        if changed { changes.push((name, bytes)); }
                    }
                    if !changes.is_empty() { self.edit(|e| {
                        for (name, bytes) in changes { attrs::store_on_domain(e,d.key,gp::GEOMETRY,name,BOOLEAN,domain,&bytes)?; }
                        Ok(())
                    })?; }
                }
                "active" => {
                    let selected = view.curves().find(|(c, p)| view.editable(&styles, *c) && view.selected(*c,p.clone()));
                    if let Some((c, _)) = selected {
                        let i = (view.material(c).max(0) as usize).min(styles.len() - 1);
                        self.gp_object_material_slot(object, i)?;
                        break;
                    }
                }
                "assign" => {
                    let picked = view.picked(&styles);
                    if picked.is_empty() { continue; }
                    let fills = view.attr("fill_id");
                    let selected_fills: HashSet<_> = picked.iter().filter_map(|&c| {
                        let id = int(fills,c,0); (id != 0).then_some(id)
                    }).collect();
                    let changes = view.curves().filter_map(|(c, _)| {
                        (view.material(c) != slot && (picked.binary_search(&c).is_ok() || selected_fills.contains(&int(fills,c,0))))
                            .then_some((c,slot.to_le_bytes()))
                    }).collect::<Vec<_>>();
                    let count = view.count(CURVE);
                    if !changes.is_empty() { self.edit(|e| patch(e,d.key,"material_index",INT,CURVE,count,[0;4],&changes))?; }
                }
                _ => unreachable!(),
            }
        }
        Ok(true)
    }

    pub fn gp_stroke_cleanup(&mut self, object: Handle, data: Handle, scene: Handle, scope: &str, limit: Option<usize>) -> Result<bool> {
        let styles = if limit.is_some() { self.gp_edit_styles(object)? } else { Vec::new() };
        let mut changed = false;
        for (layer, d) in self.gp_edit_drawings(data, scene, scope)? {
            let view = Drawing::new(self, layer, d)?;
            let guide = view.attr(".is_fill_guide");
            if limit.is_none() && guide.is_none() { continue; }
            let drop = view.curves().filter_map(|(c,p)| {
                (if let Some(limit) = limit { p.len() <= limit && view.editable(&styles,c) } else { int(guide,c,0) != 0 }).then_some(c)
            }).collect::<Vec<_>>();
            if !drop.is_empty() { self.gp_strokes(d,"remove",&[],Some(&drop))?; }
            if limit.is_none() { self.gp_attribute_remove(d,".is_fill_guide")?; }
            changed |= !drop.is_empty() || limit.is_none();
        }
        Ok(changed)
    }

    pub fn gp_stroke_caps(&mut self, object: Handle, data: Handle, scene: Handle, mode: &str) -> Result<()> {
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data, scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let picked = v.picked(&styles);
            if picked.is_empty() { continue; }
            let count = v.count(CURVE);
            let ops: Vec<_> = [("start_cap","END"),("end_cap","START")].into_iter().filter_map(|(name,skip)| {
                (mode != skip).then(|| (name, picked.iter().map(|&c| (c,[match mode {
                    "ROUND" => 0, "FLAT" => 1, _ => u8::from(int(v.attr(name),c,0) != 1),
                }])).collect::<Vec<_>>()))
            }).collect();
            self.edit(|e| { for (name,changes) in ops { patch(e,d.key,name,INT8,CURVE,count,[0],&changes)?; } Ok(()) })?;
        }
        Ok(())
    }

    pub fn gp_stroke_resolution(&mut self, object: Handle, data: Handle, scene: Handle, resolution: i32) -> Result<()> {
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data, scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            if v.curves().all(|(c,_)| int(v.attr("curve_type"),c,0) == 1) { continue; }
            let changes = v.picked(&styles).into_iter().map(|c| (c,resolution.to_le_bytes())).collect::<Vec<_>>();
            let count = v.count(CURVE);
            if !changes.is_empty() { self.edit(|e| patch(e,d.key,"resolution",INT,CURVE,count,12_i32.to_le_bytes(),&changes))?; }
        }
        Ok(())
    }

    pub fn gp_stroke_uv_reset(&mut self, object: Handle, data: Handle, scene: Handle) -> Result<()> {
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let selected = v.picked(&styles);
            if selected.is_empty() { continue; }
            let count = v.count(CURVE);
            let names = ["uv_rotation","uv_translation","uv_scale","uv_shear"].map(|name| v.attr(name).map(|_| name));
            if names.iter().all(Option::is_none) { continue; }
            self.edit(|e| {
                if selected.len() == count {
                    return attrs::remove_matching(e,d.key,gp::GEOMETRY,|name| names.contains(&Some(name)));
                }
                for (i,name) in names.into_iter().enumerate().filter_map(|(i,n)| n.map(|n| (i,n))) {
                    if matches!(i,1|2) {
                        let default = floats::<2,8>([if i == 2 {1.} else {0.};2]);
                        let changes: Vec<_> = selected.iter().map(|&c| (c,default)).collect();
                        patch(e,d.key,name,FLOAT2,CURVE,count,default,&changes)?;
                    } else {
                        let changes: Vec<_> = selected.iter().map(|&c| (c,[0;4])).collect();
                        patch(e,d.key,name,FLOAT,CURVE,count,[0;4],&changes)?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn gp_stroke_fill_type(&mut self, object: Handle, data: Handle, scene: Handle, mode: &str, individual: bool) -> Result<()> {
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let picked = v.picked(&styles);
            if picked.is_empty() { continue; }
            let fill = v.attr("fill_id");
            if mode == "SEPARATE" && fill.is_none() { continue; }
            let n = v.count(CURVE);
            let mut next = (0..n).map(|c| int(fill,c,0)).max().unwrap_or(0).max(0);
            let mut ids = Vec::new();
            let mut opacity = Vec::new();
            let mut hidden = Vec::new();
            for c in picked.iter().copied() {
                let old = int(fill,c,0);
                let mut id = old;
                match mode {
                    "STROKE" => id = 0,
                    "SEPARATE" if !individual && !ids.is_empty() => id = next,
                    "SEPARATE" => { next = next.checked_add(1).ok_or_else(|| ShimError::range("fill id overflow"))?; id = next; }
                    _ if old == 0 => {
                        next = next.checked_add(1).ok_or_else(|| ShimError::range("fill id overflow"))?;
                        id = next;
                        opacity.push((c,1_f32.to_le_bytes()));
                    }
                    _ => (),
                }
                if id != old { ids.push((c,id.to_le_bytes())); }
                if mode != "SEPARATE" { hidden.push((c,[u8::from(mode == "FILL")])); }
            }
            let hide = v.attr("hide_stroke");
            let remove_fill = mode == "STROKE" && (0..n).all(|c| int(fill,c,0) == 0 || picked.binary_search(&c).is_ok());
            let remove_hide = matches!(mode,"STROKE"|"BOTH") && (0..n).all(|c| int(hide,c,0) == 0 || picked.binary_search(&c).is_ok());
            let create_radius = matches!(mode,"STROKE"|"BOTH") && !remove_hide && v.attr("radius").is_none();
            let points = v.count(POINT);
            self.edit(|e| {
                if !remove_fill && !ids.is_empty() { patch(e,d.key,"fill_id",INT,CURVE,n,[0;4],&ids)?; }
                if !remove_hide && !hidden.is_empty() { patch(e,d.key,"hide_stroke",BOOLEAN,CURVE,n,[0],&hidden)?; }
                if !opacity.is_empty() { patch(e,d.key,"fill_opacity",FLOAT,CURVE,n,1_f32.to_le_bytes(),&opacity)?; }
                if create_radius { patch(e,d.key,"radius",FLOAT,POINT,points,0.005_f32.to_le_bytes(),&[])?; }
                attrs::remove_matching(e,d.key,gp::GEOMETRY,|name| {
                    (remove_fill && name == "fill_id") || (remove_hide && name == "hide_stroke")
                })
            })?;
        }
        Ok(())
    }

    pub fn gp_stroke_start(&mut self, object: Handle, data: Handle, scene: Handle) -> Result<()> {
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let cyclic = v.attr("cyclic");
            if !v.curves().any(|(c,_)| int(cyclic,c,0)!=0) { continue; }
            let mut map = Vec::new();
            let mut selected = false;
            for (c,p) in v.curves() {
                if !v.editable(&styles,c) { continue; }
                let Some(start) = p.clone().find(|&i| gp_point_selection(v.selection,c,i)) else { continue; };
                selected=true;
                if start==p.start || int(cyclic,c,0)==0 { continue; }
                if map.is_empty() { map = (0..v.count(POINT)).map(Some).collect(); }
                map[p.clone()].rotate_left(start - p.start);
            }
            if selected {
                let count=v.count(CURVE);
                self.edit(|e| {
                    if !map.is_empty() { attrs::remap(e,d.key,gp::GEOMETRY,&[(POINT,&map)])?; }
                    discard_custom_knots(e,d.key,count)?;
                    discard_deform(e,d.key)
                })?;
            }
        }
        Ok(())
    }

    pub fn gp_stroke_corner(&mut self, object: Handle, data: Handle, scene: Handle, angle: f32, handles: bool) -> Result<()> {
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let miter = v.attr("miter_angle");
            if angle == 0. && miter.is_none() { continue; }
            let ty = v.attr("curve_type");
            let l = v.attr(SELECTION[1]);
            let r = v.attr(SELECTION[2]);
            let mut changes = Vec::new();
            for (c,p) in v.curves().filter(|(c,_)| v.editable(&styles,*c)) {
                for i in p {
                    if gp_point_selection(v.selection,c,i) || handles && int(ty,c,0) == 2
                        && (gp_point_selection(l,c,i) || gp_point_selection(r,c,i))
                    { changes.push((i,angle.to_le_bytes())); }
                }
            }
            let n = v.count(POINT);
            if changes.is_empty() { continue; }
            if angle == 0. && changes.len() == n { self.gp_attribute_remove(d,"miter_angle")?; }
            else { self.edit(|e| patch(e,d.key,"miter_angle",FLOAT,POINT,n,[0;4],&changes))?; }
        }
        Ok(())
    }

    pub fn gp_stroke_handles(&mut self, object: Handle, data: Handle, scene: Handle, kind: i32) -> Result<()> {
        use crate::dom::grease_pencil_splines::update_bezier_handles;
        let styles = self.gp_edit_styles(object)?;
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let ty = v.attr("curve_type");
            if !v.curves().any(|(c,_)| int(ty,c,0) == 2) { continue; }
            let cyclic = v.attr("cyclic");
            let pos = v.attr("position");
            let handles = [v.attr("handle_left"),v.attr("handle_right")];
            let types = [v.attr("handle_type_left"),v.attr("handle_type_right")];
            let selection = [v.attr(SELECTION[1]),v.attr(SELECTION[2])];
            let p = |i| Vec3::from_array(float(pos,i,[0.;3]));
            let mut new_types = [Vec::new(),Vec::new()];
            let mut new_handles = [Vec::new(),Vec::new()];
            for (c, points) in v.curves().filter(|(c,_)| int(ty,*c,0) == 2) {
                let can_edit = v.editable(&styles,c);
                let closed = int(cyclic,c,0) != 0;
                for i in points.clone() {
                    let center = p(i);
                    let old = types.map(|a| int(a,i,0));
                    let new = std::array::from_fn(|side| {
                        if can_edit && (gp_point_selection(v.selection,c,i) || gp_point_selection(selection[side],c,i)) {
                            if kind == 4 { if old[side] == 0 { 3 } else { 0 } }
                            else { kind }
                        } else { old[side] }
                    });
                    let before = handles.map(|a| Vec3::from_array(float(a,i,[0.;3])));
                    let neighbors = (points.len() > 1).then(|| {
                        let prev = if i > points.start { p(i-1) } else if closed { p(points.end-1) } else { center*2.-p(i+1) };
                        let next = if i+1 < points.end { p(i+1) } else if closed { p(points.start) } else { center*2.-p(i-1) };
                        [prev,next]
                    });
                    let after = update_bezier_handles(center,neighbors,new,before,true);
                    for side in 0..2 {
                        if old[side] != new[side] { new_types[side].push((i,[new[side] as u8])); }
                        if before[side] != after[side] { new_handles[side].push((i,floats::<3,12>(after[side].to_array()))); }
                    }
                }
            }
            let n = v.count(POINT);
            if new_types.iter().all(Vec::is_empty) && new_handles.iter().all(Vec::is_empty) { continue; }
            self.edit(|e| {
                for (i,name) in ["handle_type_left","handle_type_right"].into_iter().enumerate() {
                    if !new_types[i].is_empty() { patch(e,d.key,name,INT8,POINT,n,[0],&new_types[i])?; }
                }
                for (i,name) in ["handle_left","handle_right"].into_iter().enumerate() {
                    if !new_handles[i].is_empty() { patch(e,d.key,name,FLOAT3,POINT,n,[0;12],&new_handles[i])?; }
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    pub fn gp_stroke_snap(&mut self, object: Handle, data: Handle, scene: Handle, grid: Option<f32>, offset: bool) -> Result<()> {
        let cursor = Vec3::from_array(self.value(scene)?.floats("cursor.location"));
        for (layer,d) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let v = Drawing::new(self,layer,d)?;
            let world = self.gp_layer_world(object,layer)?;
            let inverse = world.inverse();
            if !inverse.is_finite() { continue; }
            let cursor = inverse.transform_point3(cursor);
            let ty = v.attr("curve_type");
            let n = v.count(POINT);
            let names=["position","handle_left","handle_right"];
            let attributes=names.map(|name|v.attr(name));
            let selections=SELECTION.map(|name|v.attr(name));
            let mut ops:[Vec<(usize,[u8;12])>;3]=std::array::from_fn(|_|Vec::new());
            if let Some(grid)=grid {
                for (c,points) in v.curves() {
                    let width=if int(ty,c,0)==2 {3}else{1};
                    for index in points {
                        for i in 0..width {
                            if !gp_point_selection(selections[i],c,index) { continue; }
                            let p=Vec3::from_array(float(attributes[i],index,[0.;3]));
                            let q=inverse.transform_point3((world.transform_point3(p)/grid+Vec3::splat(0.5)).floor()*grid);
                            if p!=q { ops[i].push((index,floats::<3,12>(q.to_array()))); }
                        }
                    }
                }
            } else {
                if !v.curves().any(|(c,p)|p.into_iter().any(|i|gp_point_selection(selections[0],c,i) ||
                    int(ty,c,0)==2 && (1..3).any(|side|gp_point_selection(selections[side],c,i)))) { continue; }
                use crate::dom::grease_pencil_splines::update_bezier_handles;
                let cyclic=v.attr("cyclic");
                let types=[v.attr("handle_type_left"),v.attr("handle_type_right")];
                let stored=|i|Vec3::from_array(float(attributes[0],i,[0.;3]));
                for (c,points) in v.curves() {
                    let delta=cursor-stored(points.start);
                    let position=|i| {
                        let p=stored(i);
                        if gp_point_selection(selections[0],c,i) {
                            if offset {p+delta} else {cursor}
                        } else {p}
                    };
                    let bezier=int(ty,c,0)==2 && attributes[1..].iter().all(Option::is_some);
                    let closed=int(cyclic,c,0)!=0;
                    for i in points.clone() {
                        let p=position(i);
                        if p!=stored(i) { ops[0].push((i,floats::<3,12>(p.to_array()))); }
                        if !bezier { continue; }
                        let old=[attributes[1],attributes[2]].map(|a|Vec3::from_array(float(a,i,[0.;3])));
                        let neighbors=(points.len()>1).then(|| {
                            let prev=if i>points.start {position(i-1)} else if closed {position(points.end-1)} else {p*2.-position(i+1)};
                            let next=if i+1<points.end {position(i+1)} else if closed {position(points.start)} else {p*2.-position(i-1)};
                            [prev,next]
                        });
                        let new=update_bezier_handles(p,neighbors,types.map(|a|int(a,i,0)),old,false);
                        for side in 0..2 {
                            if old[side]!=new[side] { ops[side+1].push((i,floats::<3,12>(new[side].to_array()))); }
                        }
                    }
                }
            }
            if ops.iter().any(|a|!a.is_empty()) { self.edit(|e| {
                for (name,changes) in names.into_iter().zip(&ops) {
                    if !changes.is_empty() { patch(e,d.key,name,FLOAT3,POINT,n,[0;12],changes)?; }
                }
                Ok(())
            })?; }
        }
        Ok(())
    }
}
