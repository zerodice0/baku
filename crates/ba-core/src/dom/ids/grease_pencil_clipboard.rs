use super::*;
use glam::{Mat4, Vec3};
use std::collections::BTreeMap;

pub(in crate::dom) struct GpClipboard {
    layers: Vec<(String, Vec<Drawing>)>,
    world: Mat4,
    materials: Option<crate::dom::editor_clipboard::IdClipboard>,
    material_ids: Vec<Option<u64>>,
}

struct Column {
    kind: AttrType,
    domain: u8,
    bytes: Vec<u8>,
}

struct Drawing {
    offsets: Vec<usize>,
    columns: BTreeMap<String, Column>,
    groups: Vec<String>,
    weights: Vec<Vec<(usize, f32)>>,
}

fn matrix(engine: &NativeEngine, object: Handle) -> Result<Mat4> {
    let v: [f32; 16] = serde_json::from_value(engine.get_json(object, "matrix_world")?)?;
    Ok(Mat4::from_cols_array(&v))
}

fn layer_matrix(v: Value<'_>) -> Mat4 {
    crate::dom::render::grease_pencil::record_transform(v, "translation", "rotation", "scale")
}

fn transform_element(name: &str, kind: AttrType, transform: Mat4, elem: &[u8], out: &mut Vec<u8>) -> Result<()> {
    if transform != Mat4::IDENTITY && matches!(name, "position" | "handle_left" | "handle_right") && kind.size() == Some(12) {
        let p = Vec3::from_array(std::array::from_fn(|i| f32::from_le_bytes(elem[i*4..i*4+4].try_into().unwrap())));
        let p = transform.transform_point3(p);
        if !p.is_finite() { return Err(ShimError::value("non-finite pasted Grease Pencil point")); }
        for value in p.to_array() { out.extend_from_slice(&value.to_le_bytes()); }
    } else { out.extend_from_slice(elem); }
    Ok(())
}

impl Drawing {
    fn capture(v: Value<'_>, select: bool, curve_domain: bool, transform: Mat4) -> Result<Self> {
        let old = gp::offsets(v).ok_or_else(|| ShimError::range("invalid Grease Pencil offsets"))?;
        let n = *old.last().unwrap();
        let selection = gp::attr(v, gp::GEOMETRY, ".selection");
        let selected = |c, p| !select || selection.and_then(|a| a.int(if a.domain == 4 {c} else {p})).is_none_or(|value| value != 0);
        let mut points = Vec::new();
        let mut curves = Vec::new();
        let mut offsets = vec![0];
        let mut whole = Vec::new();
        for (c, w) in old.windows(2).enumerate() {
            let range = w[0]..w[1];
            let all = range.clone().all(|p| selected(c,p));
            if all || curve_domain && range.clone().any(|p| selected(c,p)) {
                points.extend(range);
                curves.push(c); whole.push(true); offsets.push(points.len());
            } else if !curve_domain {
                for run in range.collect::<Vec<_>>().chunk_by(|a,b| selected(c,*a) == selected(c,*b)) {
                    if selected(c,run[0]) {
                        points.extend_from_slice(run); curves.push(c); whole.push(false); offsets.push(points.len());
                    }
                }
            }
        }
        let mut columns = BTreeMap::new();
        for a in gp::attributes(v, gp::GEOMETRY).filter(|a| matches!(a.domain, 0 | 4) && (!select || a.name != ".selection")) {
            let map = if a.domain == 4 { &curves } else { &points };
            let width = a.kind.size().ok_or_else(|| ShimError::unsupported(format!("copy Grease Pencil attribute {}", a.name)))?;
            let mut bytes = Vec::with_capacity(map.len() * width);
            for (index, &old) in map.iter().enumerate() {
                let elem = a.element(old).ok_or_else(|| ShimError::range("malformed Grease Pencil attribute"))?;
                if a.name == "cyclic" && !whole[index] { bytes.resize(bytes.len() + width,0); }
                else { transform_element(a.name, a.kind, transform, elem, &mut bytes)?; }
            }
            columns.insert(a.name.to_owned(), Column {kind:a.kind,domain:a.domain,bytes});
        }
        let groups = grease_pencil_weights::names(v,false);
        let weights = if groups.is_empty() { Vec::new() } else {
            let source = grease_pencil_weights::read(v,false,n,groups.len());
            points.into_iter().map(|i| source[i].clone()).collect()
        };
        Ok(Self {offsets,columns,groups:groups.into_iter().map(str::to_owned).collect(),weights})
    }

    fn count(&self, domain: u8) -> usize {
        if domain == 4 { self.offsets.len() - 1 } else { *self.offsets.last().unwrap() }
    }
}

fn write_drawings(e: &mut Edit<'_>, key: Key, chunks: &[(&Drawing, bool)], transform: Mat4, materials: &[i32], domain: u8) -> Result<()> {
    let mut offsets = vec![0usize];
    let mut columns = BTreeMap::new();
    for &(drawing, _) in chunks {
        let start = *offsets.last().unwrap();
        offsets.extend(drawing.offsets.iter().skip(1).map(|offset| start + offset));
        for (name,column) in &drawing.columns {
            if name == ".selection" { continue; }
            if let Some(before) = columns.insert(name.as_str(), (column.kind,column.domain)) && before != (column.kind,column.domain) {
                return Err(ShimError::value(format!("conflicting Grease Pencil attribute {name}")));
            }
        }
    }
    if offsets.len() > gp::MAX_RECORDS + 1 || offsets.last().copied().unwrap() > gp::MAX_POINTS { return Err(ShimError::range("Grease Pencil clip paste geometry budget")); }
    columns.insert(".selection",(AttrType(0),domain));
    if !materials.is_empty() { columns.entry("material_index").or_insert((AttrType(3),4)); }
    write_offsets(e,key,&offsets)?;
    let mut output = Vec::with_capacity(columns.len());
    for (name,(kind,d)) in columns {
        let width = kind.size().filter(|&n| n > 0).ok_or_else(|| ShimError::unsupported(format!("paste Grease Pencil attribute {name}")))?;
        let total = if d == 4 { offsets.len()-1 } else { *offsets.last().unwrap() };
        let default = attrs::encode(kind,&match name {"radius"=>json!(0.01),"opacity"=>json!(1.),_=>attrs::zero(kind)})?;
        let mut bytes = Vec::with_capacity(total*width);
        for &(drawing,pasted) in chunks {
            let count = drawing.count(d);
            if name == ".selection" { bytes.resize(bytes.len()+count,u8::from(pasted)); continue; }
            for i in 0..count {
                let source = drawing.columns.get(name).and_then(|c| c.bytes.get(i*width..(i+1)*width)).unwrap_or(&default);
                if pasted && name == "material_index" && width == 4 {
                    let index = i32::from_le_bytes(source.try_into().unwrap());
                    let new = usize::try_from(index).ok().and_then(|i| materials.get(i)).copied().unwrap_or(0);
                    bytes.extend_from_slice(&new.to_le_bytes());
                } else { transform_element(name, kind, if pasted {transform} else {Mat4::IDENTITY}, source, &mut bytes)?; }
            }
        }
        output.push((name,kind,d,total,bytes));
    }
    attrs::store_columns(e,key,gp::GEOMETRY,&output)?;
    if chunks.iter().any(|(d,_)| !d.groups.is_empty()) {
        let mut names = Vec::new();
        let mut rows = Vec::new();
        for &(drawing,_) in chunks {
            let map: Vec<_> = drawing.groups.iter().map(|name| {
                if let Some(i) = names.iter().position(|n| *n == name.as_str()) { i } else { names.push(name.as_str()); names.len()-1 }
            }).collect();
            for i in 0..drawing.count(0) {
                rows.push(drawing.weights.get(i).into_iter().flatten().map(|&(group,w)| (map[group],w)).collect());
            }
        }
        grease_pencil_weights::store(e,key,false,&names,&rows)?;
    }
    Ok(())
}

impl NativeEngine {
    pub fn gp_has_clipboard(&self) -> bool { self.editor_clipboard.grease.is_some() }

    pub fn gp_copy_clipboard(&mut self, object: Handle, data: Handle, scene: Handle) -> Result<bool> {
        let scene = self.value(scene)?;
        let frame = scene.int("r.cfra") as i32;
        let curve_domain = scene.follow("toolsettings").is_some_and(|v| v.int("gpencil_selectmode_edit") == 1);
        let mut layers = Vec::new();
        let mut used = HashSet::new();
        for layer in self.gp_nodes(data,None,gp::LAYER)? {
            if !self.gp_layer_editable(layer)? { continue; }
            let raw = self.value(layer)?;
            let name = raw.string("base.name");
            let mut copies = Vec::new();
            for (_,_,drawing) in self.gp_editable_layer_frames(layer,frame)? {
                let copy = Drawing::capture(self.value(drawing)?,true,curve_domain,layer_matrix(raw))?;
                if copy.count(4) != 0 {
                    if let Some(col) = copy.columns.get("material_index") {
                        used.extend(col.bytes.chunks_exact(4).map(|s| i32::from_le_bytes(s.try_into().unwrap())));
                    } else { used.insert(0); }
                    copies.push(copy);
                }
            }
            if !copies.is_empty() { layers.push((name.to_owned(),copies)); }
        }
        if layers.is_empty() { self.editor_clipboard.grease = None; return Ok(false); }
        let mut roots = Vec::new();
        let mut unique = HashSet::new();
        let material_ids = self.gp_materials(data)?.into_iter().enumerate().map(|(i,h)| {
            h.filter(|_| used.contains(&(i as i32))).map(|h| { if unique.insert(h) { roots.push(h); } h.old() })
        }).collect();
        let materials = (!roots.is_empty()).then(|| crate::dom::editor_clipboard::IdClipboard::copy(self,&roots)).transpose()?;
        self.editor_clipboard.grease = Some(std::sync::Arc::new(GpClipboard {layers,world:matrix(self,object)?,materials,material_ids}));
        Ok(true)
    }

    pub fn gp_paste_clipboard(&mut self, object: Handle, data: Handle, scene: Handle, by_layer: bool, back: bool, keep_world: bool) -> Result<()> {
        let clip = self.editor_clipboard.grease.clone().ok_or_else(|| ShimError::value("No Grease Pencil clipboard"))?;
        let scene_raw = self.value(scene)?;
        let frame = scene_raw.int("r.cfra") as i32;
        let tool = scene_raw.follow("toolsettings");
        let domain = if tool.is_some_and(|v| v.int("gpencil_selectmode_edit") == 1) {4} else {0};
        let autokey = tool.is_some_and(|v| v.int("autokey_mode") & 1 != 0);
        let mut layers = Vec::new();
        for layer in self.gp_nodes(data,None,gp::LAYER)? {
            if self.gp_layer_editable(layer)? { layers.push(layer); }
        }
        let active = self.gp_active_node(data,false)?.filter(|h| layers.contains(h));
        let mut jobs: Vec<(Handle,Vec<&Drawing>)> = Vec::new();
        for (name,drawings) in &clip.layers {
            let layer = if by_layer { layers.iter().copied().find(|&h| self.value(h).is_ok_and(|v| v.string("base.name") == name)).or(active) } else { active };
            let layer = layer.ok_or_else(|| ShimError::value("No editable active Grease Pencil layer to paste into"))?;
            if let Some((_,target)) = jobs.iter_mut().find(|(h,_)| *h == layer) { target.extend(drawings); }
            else { jobs.push((layer,drawings.iter().collect())); }
        }
        let world = if keep_world { let to = matrix(self,object)?; if to.determinant().abs() <= 1e-20 { return Err(ShimError::value("singular target object matrix")); } to.inverse() * clip.world } else { Mat4::IDENTITY };
        let imported = clip.materials.as_ref().map(|c| c.paste(self,true)).transpose()?.unwrap_or_default();
        let mut existing = self.gp_materials(data)?;
        let mut materials = Vec::new();
        for old in &clip.material_ids {
            let Some(material) = old.and_then(|old| imported.get(&old)).copied() else { materials.push(0); continue };
            let at = if let Some(index) = existing.iter().position(|&item| item == Some(material)) { index } else {
                let l = existing.len();
                self.gp_edit_material(data,"append",Some(material),0)?;
                existing.push(Some(material)); l
            };
            materials.push(at as i32);
        }
        for layer in layers {
            let job = jobs.iter().find(|(h,_)| *h == layer).map(|(_,copy)| copy.as_slice());
            if job.is_some() && (self.gp_frame_at(layer,frame)?.is_none() || autokey && !self.gp_frames(layer)?.contains(&frame)) { self.gp_edit_frame(layer,"new",frame,0,false)?; }
            let transform = layer_matrix(self.value(layer)?);
            if job.is_some() && transform.determinant().abs() <= 1e-20 { return Err(ShimError::value("singular target layer matrix")); }
            for (_,_,drawing) in self.gp_editable_layer_frames(layer,frame)? {
                if let Some(copy) = job {
                    let original = Drawing::capture(self.value(drawing)?,false,domain==4,Mat4::IDENTITY)?;
                    let chunks: Vec<_> = if back { copy.iter().map(|&d| (d,true)).chain(std::iter::once((&original,false))).collect() }
                        else { std::iter::once((&original,false)).chain(copy.iter().map(|&d| (d,true))).collect() };
                    self.edit(|e| write_drawings(e,drawing.key,&chunks,transform.inverse()*world,&materials,domain))?;
                } else {
                    let raw = self.value(drawing)?;
                    let (points, curves) = gp::counts(raw).ok_or_else(|| ShimError::range("invalid Grease Pencil drawing sizes"))?;
                    let count = if domain==4 {curves} else {points};
                    self.edit(|e| {
                        if let Some(selection) = gp::attr(e.value(drawing.key)?,gp::GEOMETRY,".selection")
                            && selection.domain != domain
                        {
                            attrs::remove_matching(e,drawing.key,gp::GEOMETRY,|name| name == ".selection")?;
                        }
                        attrs::store(e,drawing.key,gp::GEOMETRY,".selection",AttrType(0),domain,count,&vec![0;count])
                    })?;
                }
            }
        }
        Ok(())
    }
}
