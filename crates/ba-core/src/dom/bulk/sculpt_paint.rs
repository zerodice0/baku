use super::*;
use crate::dom::Kind;

const HIDE: [&str; 3] = [".hide_vert", ".hide_edge", ".hide_poly"];
const DOMAINS: [MeshAttributeDomain; 3] = [
    MeshAttributeDomain::Point, MeshAttributeDomain::Edge, MeshAttributeDomain::Face,
];

fn paint_location(engine: &NativeEngine, scene: Handle, slot: &str) -> Result<Option<(Handle, &'static str)>> {
    let Some(settings) = engine.ptr(scene, "toolsettings")? else { return Ok(None); };
    if slot == "imapaint" { return Ok(Some((settings, "imapaint.paint"))); }
    Ok(engine.ptr(settings, slot)?.map(|h| (h, "paint")))
}

fn brush_color_srgb(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(|v| if v < 0.0031308 { if v < 0. { 0. } else { 12.92 * v } }
                     else { 1.055 * v.powf(1. / 2.4) - 0.055 })
}

fn active_sculpt_color<'a>(mesh:ba_blend::Value<'_>,attrs:&'a [AttrInfo])->Option<&'a AttrInfo>{
    let active=mesh.string("active_color_attribute");
    attrs.iter().find(|a|a.name==active && matches!(a.data_type,DT_FLOAT_COLOR|DT_BYTE_COLOR)
        && matches!(a.domain,DOMAIN_POINT|DOMAIN_CORNER))
}

fn read_sculpt_point_colors(mesh:ba_blend::Value<'_>,attr:&AttrInfo,n:usize,corners:&[i32])->Result<Vec<[f32;4]>> {
    if attr.domain==DOMAIN_POINT {
        let colors=read_attr_floats(mesh,attr,None,4)?;
        return Ok(colors.as_chunks::<4>().0.to_vec());
    }
    let mut sums=vec![[0.;4];n];
    let mut counts=vec![0_u32;n];
    let byte=attr.data_type==DT_BYTE_COLOR;
    let raw=if byte {Some(local_payload(mesh,attr.values_old)?)}else{None};
    let float=if byte {Vec::new()}else{read_attr_floats(mesh,attr,None,4)?};
    for (i,&v) in corners.iter().enumerate() {
        let v=v as usize;
        if let Some(raw)=raw.as_deref() {
            let off=if attr.single{0}else{i*4};
            let rgba=raw.get(off..off+4).ok_or_else(||ShimError::invalid("short corner color column"))?;
            for (v,&c) in sums[v].iter_mut().zip(rgba) { *v+=f32::from(c); }
        }else{
            for (v,&c) in sums[v].iter_mut().zip(&float[4*i..4*i+4]) { *v+=c; }
        }
        counts[v]+=1;
    }
    for (rgba,n) in sums.iter_mut().zip(counts) {
        if n==0 { *rgba=[0.,0.,0.,1.]; continue; }
        let scale=(n as f32).recip();
        if byte {
            for c in &mut rgba[..3] { *c=srgb_to_linear((*c*scale) as u8); }
            rgba[3]=f32::from((rgba[3]*scale) as u8)/255.;
        }else{
            for c in rgba { *c*=scale; }
        }
    }
    Ok(sums)
}

fn stroke_color_bytes(color:[f32;4])->[u8;4] {
    let [r,g,b,a]=color;
    [linear_to_srgb_byte(r),linear_to_srgb_byte(g),linear_to_srgb_byte(b),(a.clamp(0.,1.)*255.).round() as u8]
}

impl NativeEngine {
    pub fn mesh_paint_float_column(&self, object: Handle, name: &str, domain: MeshAttributeDomain) -> Result<Option<Vec<f32>>> {
        let (mesh, _) = self.mesh_and_object(object)?;
        let attrs = collect_attrs(mesh, &mesh_counts(mesh)?)?;
        find_attr(&attrs, name, Some(domain.code()), Some(DT_FLOAT))
            .map(|col| read_attr_floats(mesh, &col, None, 1)).transpose()
    }

    pub fn mesh_paint_int_column(&self, object: Handle, name: &str, domain: MeshAttributeDomain, boolean: bool) -> Result<Option<Vec<i32>>> {
        let (mesh, _) = self.mesh_and_object(object)?;
        let attrs = collect_attrs(mesh, &mesh_counts(mesh)?)?;
        find_attr(&attrs, name, Some(domain.code()), Some(if boolean { DT_BOOL } else { DT_INT32 }))
            .map(|col| read_attr_ints(mesh, &col, None, 1)).transpose()
    }

    pub fn mesh_paint_clear_visibility(&mut self, object: Handle) -> Result<()> {
        let existing = self.mesh_attributes(object)?;
        self.transaction(|e| {
            for name in HIDE {
                if existing.iter().any(|col| col.name == name) { e.mesh_attribute_remove(object, name)?; }
            }
            Ok(())
        })
    }

    pub fn mesh_paint_write_visibility(&mut self, object: Handle, mut hidden: [Vec<i32>; 3],
                                       from_faces: bool, face_offsets: &[i32], corner_verts: &[i32],
                                       corner_edges: &[i32], edges: &[[i32; 2]]) -> Result<()> {
        let [verts, edge_rows, faces] = &mut hidden;
        if from_faces {
            for value in [1, 0] {
                for (f, &h) in faces.iter().enumerate() {
                    if h != value { continue; }
                    let cs = face_offsets[f] as usize..face_offsets[f + 1] as usize;
                    for c in cs {
                        verts[corner_verts[c] as usize] = value;
                        edge_rows[corner_edges[c] as usize] = value;
                    }
                }
            }
        } else {
            for (i, &[a,b]) in edges.iter().enumerate() {
                edge_rows[i] = i32::from(verts[a as usize] != 0 || verts[b as usize] != 0);
            }
            for (f, offsets) in face_offsets.windows(2).enumerate() {
                faces[f] = i32::from(corner_verts[offsets[0] as usize..offsets[1] as usize]
                    .iter().any(|&v| verts[v as usize] != 0));
            }
        }
        self.transaction(|e| {
            for (i, values) in hidden.iter().enumerate() {
                let old = e.mesh_paint_int_column(object, HIDE[i], DOMAINS[i], true)?;
                if old.as_deref().is_some_and(|old| old == values.as_slice()) { continue; }
                if old.is_some() || values.iter().any(|&v| v != 0) {
                    e.mesh_attribute_set(object, HIDE[i], DOMAINS[i], MeshAttributeType::Bool, MeshAttributeValues::Ints(values))?;
                }
            }
            Ok(())
        })
    }

    pub fn mesh_paint_selection_flush(&mut self, object: Handle, face: bool, state: &mut crate::bmesh::EditSelection,
                                      face_offsets: &[i32], corner_verts: &[i32], corner_edges: &[i32], edges: &[[i32;2]]) -> Result<()> {
        if face {
            state.flags[0].fill(0);
            state.flags[1].fill(0);
            for (f, offsets) in face_offsets.windows(2).enumerate() {
                if state.flags[2][f] == 0 || state.hidden[2][f] != 0 { continue; }
                for c in offsets[0] as usize..offsets[1] as usize {
                    state.flags[0][corner_verts[c] as usize] = 1;
                    state.flags[1][corner_edges[c] as usize] = 1;
                }
            }
        } else {
            for (i, &[a,b]) in edges.iter().enumerate() {
                state.flags[1][i] = i32::from(state.flags[0][a as usize] != 0 && state.flags[0][b as usize] != 0);
            }
            for (f, offsets) in face_offsets.windows(2).enumerate() {
                state.flags[2][f] = i32::from(corner_verts[offsets[0] as usize..offsets[1] as usize]
                    .iter().all(|&v| state.flags[0][v as usize] != 0));
            }
        }
        state.validate_history();
        self.mesh_write_edit_selection(object, state)
    }

    pub fn sculpt_filter_colors(&mut self,object:Handle,mode:ba_sculpt::ColorFilter,strengths:&[f32],mask_override:Option<&[f32]>)->Result<()> {
        let (mesh,_) = self.mesh_and_object(object)?;
        let counts=mesh_counts(mesh)?;
        let attrs=collect_attrs(mesh,&counts)?;
        let active=attrs.iter().find(|a|a.name==mesh.string("active_color_attribute") &&
            matches!(a.data_type,DT_FLOAT_COLOR|DT_BYTE_COLOR) && matches!(a.domain,DOMAIN_POINT|DOMAIN_CORNER));
        let smooth=matches!(mode,ba_sculpt::ColorFilter::Smooth);
        let domain=if active.is_some_and(|a|a.domain==DOMAIN_CORNER) {MeshAttributeDomain::Corner}else{MeshAttributeDomain::Point};
        let corners=if smooth || domain==MeshAttributeDomain::Corner {read_corner_verts(mesh,&attrs,counts.corners)?}else{Vec::new()};
        let offsets=if smooth {read_face_offsets(mesh,counts.faces)?}else{Vec::new()};
        let hidden=self.foreach_get_ints(object,"vertices","hide",1)?;
        let owned_mask;
        let mask=if let Some(mask)=mask_override {mask}else {
            owned_mask=self.mesh_paint_float_column(object,".sculpt_mask",MeshAttributeDomain::Point)?.unwrap_or_default();
            &owned_mask
        };
        let mut rows=match active {
            Some(attr)=>read_attr_floats(mesh,attr,None,4)?,
            None=>vec![1.;4*counts.verts],
        };
        let point_colors=if domain==MeshAttributeDomain::Corner {
            let mut values=vec![[0.;4];counts.verts];
            let mut uses=vec![0_u32;counts.verts];
            for (&v,color) in corners.iter().zip(rows.as_chunks::<4>().0) {
                let v=v as usize;
                for (c,&value) in values[v].iter_mut().zip(color) {*c+=value;}
                uses[v]+=1;
            }
            for (color,n) in values.iter_mut().zip(uses) {
                if n>0 {for c in color {*c/=n as f32;}}
            }
            Some(values)
        } else {None};
        let points=point_colors.as_deref().unwrap_or_else(||rows.as_chunks::<4>().0);
        let colors=ba_sculpt::filter_colors(ba_sculpt::Faces{offsets:&offsets,verts:&corners},
            points,&hidden,mask,mode,strengths);
        if let Some(point_colors)=point_colors {
            if point_colors==colors {return Ok(());}
            for (&v,cell) in corners.iter().zip(rows.as_chunks_mut::<4>().0) {
                let v=v as usize;
                if point_colors[v]!=colors[v] {*cell=colors[v];}
            }
        } else {
            if active.is_some() && points==colors.as_slice() {return Ok(());}
            rows.clear();rows.extend(colors.into_iter().flatten());
        }
        let kind=if active.is_some_and(|a|a.data_type==DT_BYTE_COLOR) {MeshAttributeType::ByteColor}else{MeshAttributeType::FloatColor};
        let (name,create)=if let Some(active)=active {(active.name.clone(),false)}else{
            let mut name="Color".to_owned();
            for i in 1.. {
                if !attrs.iter().any(|a|a.name==name) {break;}
                name=format!("Color.{i:03}");
            }
            (name,true)
        };
        let mesh=self.handle(Key::id(mesh.old()))?;
        if kind==MeshAttributeType::ByteColor {
            let bytes:Vec<_>=rows.into_iter().enumerate().map(|(i,f)|{
                if i%4==3 {(f.clamp(0.,1.)*255.).round() as u8}else{linear_to_srgb_byte(f)}
            }).collect();
            self.mesh_attribute_set(mesh,&name,domain,kind,MeshAttributeValues::Bytes(&bytes))?;
        }else{
            self.mesh_attribute_set(mesh,&name,domain,kind,MeshAttributeValues::Floats(&rows))?;
        }
        if create {
            self.set_json(mesh,"active_color_attribute",serde_json::Value::String(name.clone()))?;
            self.set_json(mesh,"default_color_attribute",serde_json::Value::String(name))?;
        }
        Ok(())
    }

    /// Entering vertex paint gives a mesh without an active color a white corner byte layer.
    pub fn mesh_ensure_active_color(&mut self, object: Handle) -> Result<()> {
        let mesh = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
        let value = self.value(mesh)?;
        if value.ptr("id.lib") != 0 { return Ok(()); }
        let active = value.string("active_color_attribute").to_owned();
        let attributes = self.mesh_attributes(mesh)?;
        if attributes.iter().any(|a| a.name == active && matches!(a.data_type, "FLOAT_COLOR" | "BYTE_COLOR")
            && matches!(a.domain, "POINT" | "CORNER")) { return Ok(()); }
        let mut name = "Attribute".to_owned();
        for i in 1.. {
            if !attributes.iter().any(|a| a.name == name) { break; }
            name = format!("Attribute.{i:03}");
        }
        let corners = self.mesh_attribute_domain_count(mesh, MeshAttributeDomain::Corner)?;
        self.mesh_attribute_set(mesh, &name, MeshAttributeDomain::Corner, MeshAttributeType::ByteColor,
            MeshAttributeValues::Bytes(&vec![255; corners * 4]))?;
        self.set_json(mesh, "active_color_attribute", serde_json::Value::String(name.clone()))?;
        self.set_json(mesh, "default_color_attribute", serde_json::Value::String(name))?;
        Ok(())
    }

    pub fn sculpt_stroke_color_input(&self,object:Handle)->Result<Vec<[f32;4]>> {
        let (mesh,_)=self.mesh_and_object(object)?;
        let counts=mesh_counts(mesh)?;
        let attrs=collect_attrs(mesh,&counts)?;
        let Some(attr)=active_sculpt_color(mesh,&attrs) else{return Ok(Vec::new());};
        let corners=if attr.domain==DOMAIN_CORNER{read_corner_verts(mesh,&attrs,counts.corners)?}else{Vec::new()};
        read_sculpt_point_colors(mesh,attr,counts.verts,&corners)
    }

    pub fn sculpt_stroke_write_colors(&mut self,object:Handle,rows:&[(usize,[f32;4])])->Result<()> {
        let (mesh,_)=self.mesh_and_object(object)?;
        let counts=mesh_counts(mesh)?;
        let attrs=collect_attrs(mesh,&counts)?;
        let Some(attr)=active_sculpt_color(mesh,&attrs) else{
            let mesh=self.handle(Key::id(mesh.old()))?;
            let mut name="Color".to_owned();
            for i in 1.. {
                if !attrs.iter().any(|attr|attr.name==name){break;}
                name=format!("Color.{i:03}");
            }
            let mut colors=vec![[1.;4];counts.verts];
            for &(v,color) in rows {colors[v]=color;}
            self.mesh_attribute_set(mesh,&name,MeshAttributeDomain::Point,MeshAttributeType::FloatColor,
                MeshAttributeValues::Floats(colors.as_flattened()))?;
            self.set_json(mesh,"active_color_attribute",serde_json::Value::String(name.clone()))?;
            return self.set_json(mesh,"default_color_attribute",serde_json::Value::String(name)).map(|_|());
        };
        if rows.is_empty(){return Ok(());}
        let name=attr.name.clone();
        let ty=attr.data_type;
        let corner_rows;
        let (domain,rows)=if attr.domain==DOMAIN_CORNER {
            let corners=read_corner_verts(mesh,&attrs,counts.corners)?;
            corner_rows=corners.into_iter().enumerate().filter_map(|(i,v)|
                rows.binary_search_by_key(&(v as usize),|r|r.0).ok().map(|r|(i,rows[r].1))).collect::<Vec<_>>();
            (MeshAttributeDomain::Corner,corner_rows.as_slice())
        }else{(MeshAttributeDomain::Point,rows)};
        self.mesh_paint_color_rows(object,&name,domain,ty,rows)
    }

    pub fn mesh_paint_color_is_byte(&self, object: Handle) -> Result<bool> {
        let (mesh, _) = self.mesh_and_object(object)?;
        let attrs = collect_attrs(mesh, &mesh_counts(mesh)?)?;
        Ok(active_sculpt_color(mesh,&attrs).is_some_and(|a|a.data_type==DT_BYTE_COLOR))
    }

    pub fn mesh_paint_active_color_rows(
        &mut self, object: Handle, rows: &[(usize, [f32; 4])],
    ) -> Result<bool> {
        if rows.is_empty() { return Ok(false); }
        let (mesh, _) = self.mesh_and_object(object)?;
        let attrs = collect_attrs(mesh, &mesh_counts(mesh)?)?;
        let Some(attr) = active_sculpt_color(mesh, &attrs) else { return Ok(false); };
        let domain = if attr.domain == DOMAIN_CORNER { MeshAttributeDomain::Corner }
                     else { MeshAttributeDomain::Point };
        self.mesh_paint_color_rows(object,&attr.name,domain,attr.data_type,rows)?;
        Ok(true)
    }

    fn mesh_paint_color_rows(&mut self,object:Handle,name:&str,domain:MeshAttributeDomain,ty:i64,
                             rows:&[(usize,[f32;4])])->Result<()> {
        if ty==DT_BYTE_COLOR {
            let rows=rows.iter().map(|&(i,color)|(i,stroke_color_bytes(color))).collect::<Vec<_>>();
            self.sculpt_patch_rows(object,name,domain,MeshAttributeType::ByteColor,DT_BYTE_COLOR,&rows,[255;4],
                |mesh,attr|{
                    let colors=read_attr_floats(mesh,attr,None,4)?;
                    Ok(colors.as_chunks::<4>().0.iter().copied().map(stroke_color_bytes).collect())
                },
                |colors|MeshAttributeValues::Bytes(colors.as_flattened()),|c,_|c)
        }else {
            self.sculpt_patch_rows(object,name,domain,MeshAttributeType::FloatColor,DT_FLOAT_COLOR,rows,[1.;4],
                |mesh,attr| Ok(read_attr_floats(mesh,attr,None,4)?.as_chunks::<4>().0.to_vec()),
                |colors|MeshAttributeValues::Floats(colors.as_flattened()),
                |color,endian|{
                    let mut bytes=[0;16];
                    for (chunk,c) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(color) {
                        *chunk=match endian{Endian::Little=>c.to_le_bytes(),Endian::Big=>c.to_be_bytes()};
                    }
                    bytes
                })
        }
    }

    pub fn sculpt_color_points(&mut self, object: Handle, corners:&[i32]) -> Result<Vec<[f32;4]>> {
        let (mesh, _) = self.mesh_and_object(object)?;
        let counts = mesh_counts(mesh)?;
        let n = counts.verts;
        let attrs=collect_attrs(mesh,&counts)?;
        let Some(attr)=active_sculpt_color(mesh,&attrs)
        else {
            let mesh=self.handle(Key::id(mesh.old()))?;
            let mut name="Color".to_owned();
            for i in 1.. {
                if !attrs.iter().any(|a|a.name==name) {break;}
                name=format!("Color.{i:03}");
            }
            self.mesh_attribute_set(mesh,&name,MeshAttributeDomain::Point,MeshAttributeType::FloatColor,MeshAttributeValues::Floats(&vec![1.;n*4]))?;
            self.set_json(mesh,"active_color_attribute",serde_json::Value::String(name.clone()))?;
            self.set_json(mesh,"default_color_attribute",serde_json::Value::String(name))?;
            return Ok(Vec::new());
        };
        read_sculpt_point_colors(mesh,attr,n,corners)
    }

    pub fn sculpt_mask_viewport(&mut self, view:Handle, use_vertex_color:bool, warnings:&mut Vec<String>) -> Result<()> {
        let v=self.value(view)?;
        let overlays=v.int("flag2")&4==0;
        let flags=v.int("overlay.flag");
        let show_color=use_vertex_color && v.int("shading.type")==3 && v.int("shading.color_type")!=5;
        if !overlays {
            warnings.push("Viewport overlays are disabled".into());
        } else if v.float("overlay.sculpt_mode_mask_opacity")==0. {
            warnings.push("Mask overlay opacity is currently set to 0".into());
        }
        let show_mask=overlays && flags&(1<<14)==0;
        if !show_mask && !show_color {return Ok(());}
        self.edit(|edit|{
            if show_mask {edit.int(view.key,"overlay.flag",flags|(1<<14))?;}
            if show_color {edit.int(view.key,"shading.color_type",5)?;}
            Ok(())
        })
    }

    pub fn mesh_paint_color_operation(&mut self, object: Handle, smooth: bool, from_weight: bool,
                                      transform: impl Fn([f32; 4]) -> [f32; 4]) -> Result<bool> {
        let (mesh, ob) = self.mesh_and_object(object)?;
        let mesh_handle = self.handle(Key::id(mesh.old()))?;
        let counts = mesh_counts(mesh)?;
        let attrs = collect_attrs(mesh, &counts)?;
        let edit = mesh.int("editflag");
        let active_name = mesh.string("active_color_attribute");
        let active = attrs.iter().find(|a| a.name == active_name && matches!(a.data_type, DT_FLOAT_COLOR | DT_BYTE_COLOR)
                                       && matches!(a.domain, DOMAIN_CORNER | DOMAIN_POINT));
        let domain = if active.is_some_and(|a| a.domain == DOMAIN_POINT) { MeshAttributeDomain::Point } else { MeshAttributeDomain::Corner };
        let byte = active.is_none_or(|a| a.data_type == DT_BYTE_COLOR);
        let weights = if from_weight {
            let (names, _, _) = group_names(mesh, ob);
            let index = mesh.int("vertex_group_active_index");
            let Some(name) = usize::try_from(index - 1).ok().and_then(|i| names.get(i)) else { return Ok(false); };
            Some(read_group_weights(mesh, ob, name, counts.verts, counts.verts)?)
        } else { None };
        let default = active.is_none();
        let name = if let Some(attr) = active { attr.name.clone() } else {
            let mut name = String::from("Attribute");
            for i in 1.. {
                if !attrs.iter().any(|a| a.name == name) { break; }
                name = format!("Attribute.{i:03}");
            }
            name
        };
        if smooth && domain == MeshAttributeDomain::Point { return Ok(true); }
        let size = domain.count(&counts);
        let corner_verts = if domain == MeshAttributeDomain::Corner && (smooth || from_weight || edit & 32 != 0) ||
            (!from_weight && edit & 8 != 0) {
            read_corner_verts(mesh, &attrs, counts.corners)?
        } else { Vec::new() };
        let get_bool = |name, domain, size| -> Result<Vec<i32>> {
            if let Some(col) = find_attr(&attrs, name, Some(domain), Some(DT_BOOL)) {
                read_attr_ints(mesh, &col, None, 1)
            } else { Ok(vec![0; size]) }
        };
        let enabled = if from_weight { Vec::new() } else {
            let mut enabled = vec![true; size];
            let hidden = get_bool(".hide_poly", DOMAIN_FACE, counts.faces)?;
            let selected_faces = if edit & 8 != 0 { get_bool(".select_poly", DOMAIN_FACE, counts.faces)? } else { Vec::new() };
            if domain == MeshAttributeDomain::Corner {
                let offsets = read_face_offsets(mesh, counts.faces)?;
                for (f, offs) in offsets.windows(2).enumerate() {
                    if hidden[f] != 0 || (edit & 8 != 0 && selected_faces[f] == 0) {
                        enabled[offs[0] as usize..offs[1] as usize].fill(false);
                    }
                }
            } else if hidden.iter().any(|&h| h != 0) || edit & 8 != 0 {
                let offsets = read_face_offsets(mesh, counts.faces)?;
                let owned_corners;
                let corners = if corner_verts.is_empty() {
                    owned_corners = read_corner_verts(mesh, &attrs, counts.corners)?;
                    &owned_corners
                } else { &corner_verts };
                if edit & 8 != 0 {
                    enabled.fill(false);
                    for (f, offs) in offsets.windows(2).enumerate() {
                        if selected_faces[f] != 0 {
                            for &v in &corners[offs[0] as usize..offs[1] as usize] { enabled[v as usize] = true; }
                        }
                    }
                }
                for (f, offs) in offsets.windows(2).enumerate() {
                    if hidden[f] != 0 {
                        for &v in &corners[offs[0] as usize..offs[1] as usize] { enabled[v as usize] = false; }
                    }
                }
            }
            if edit & 32 != 0 && edit & 8 == 0 {
                let selected = get_bool(".select_vert", DOMAIN_POINT, counts.verts)?;
                for (i, ok) in enabled.iter_mut().enumerate() {
                    let v = if domain == MeshAttributeDomain::Point { i } else { corner_verts[i] as usize };
                    *ok &= selected[v] != 0;
                }
            }
            enabled
        };
        if byte && smooth && !default {
            let col = active.unwrap();
            let raw = local_payload(mesh, col.values_old)?;
            let mut sums = vec![[0.0f32; 4]; counts.verts];
            let mut counts = vec![0u32; counts.verts];
            for (i, &v) in corner_verts.iter().enumerate() {
                let v = v as usize;
                let offset = if col.single { 0 } else { i * 4 };
                let row = raw.get(offset..offset + 4).ok_or_else(|| ShimError::value("truncated color buffer"))?;
                for c in 0..4 { sums[v][c] += f32::from(row[c]); }
                counts[v] += 1;
            }
            let mut color = Vec::with_capacity(size * 4);
            for (i, &v) in corner_verts.iter().enumerate() {
                let v = v as usize;
                if enabled[i] {
                    let inv = (counts[v] as f32).recip();
                    color.extend(sums[v].map(|c| (c * inv) as u8));
                } else {
                    let offset = if col.single { 0 } else { i * 4 };
                    color.extend_from_slice(&raw[offset..offset + 4]);
                }
            }
            self.mesh_attribute_set(object, &name, domain, MeshAttributeType::ByteColor, MeshAttributeValues::Bytes(&color))?;
            return Ok(true);
        }
        let mut rgba = if let Some(weights) = weights {
            let mut values = Vec::with_capacity(size * 4);
            for i in 0..size {
                let w = weights[if domain == MeshAttributeDomain::Point { i } else { corner_verts[i] as usize }];
                values.extend_from_slice(&[w,w,w,1.]);
            }
            values
        } else if let Some(col) = active { read_attr_floats(mesh, col, None, 4)? }
        else { vec![1.0; size * 4] };
        if smooth {
            if !default {
                let mut sums = vec![[0.0; 4]; counts.verts];
                let mut counts = vec![0u32; counts.verts];
                for (&v, color) in corner_verts.iter().zip(rgba.chunks_exact(4)) {
                    let v = v as usize;
                    for c in 0..4 { sums[v][c] += color[c]; }
                    counts[v] += 1;
                }
                for (i, row) in rgba.chunks_exact_mut(4).enumerate() {
                    if !enabled[i] { continue; }
                    let v = corner_verts[i] as usize;
                    let inv = (counts[v] as f32).recip();
                    row.copy_from_slice(&sums[v].map(|c| c * inv));
                }
            }
        } else if !from_weight {
            for (i, row) in rgba.chunks_exact_mut(4).enumerate() {
                if enabled[i] { row.copy_from_slice(&transform([row[0],row[1],row[2],row[3]])); }
            }
        }
        self.transaction(|e| {
            let ty = if byte { MeshAttributeType::ByteColor } else { MeshAttributeType::FloatColor };
            e.mesh_attribute_set(object, &name, domain, ty, MeshAttributeValues::Floats(&rgba))?;
            if default {
                e.set_json(mesh_handle, "active_color_attribute", serde_json::Value::String(name.clone()))?;
                e.set_json(mesh_handle, "default_color_attribute", serde_json::Value::String(name))?;
            }
            Ok(true)
        })
    }

    pub fn mesh_paint_set_face_colors(&mut self, object: Handle, default: i32, seed: i32) -> Result<()> {
        let (mesh, _) = self.mesh_and_object(object)?;
        let key = Key::id(mesh.old());
        self.writable(object)?;
        self.writable(self.handle(key)?)?;
        self.edit(|edit| {
            edit.int(key, "face_sets_color_default", i64::from(default))?;
            edit.int(key, "face_sets_color_seed", i64::from(seed))
        })
    }

    pub fn paint_context_brush(&self, scene: Handle, slot: &str) -> Result<Option<Handle>> {
        let Some((h, path)) = paint_location(self, scene, slot)? else { return Ok(None); };
        self.value(h)?.field(path).and_then(|paint| paint.follow("brush"))
            .map(|brush| self.handle(Key::id(brush.old()))).transpose()
    }

    pub fn paint_asset_reference(&self, scene: Handle, slot: &str) -> Result<Option<ba_blend::Value<'_>>> {
        let Some((h, path)) = paint_location(self, scene, slot)? else { return Ok(None); };
        Ok(self.value(h)?.field(path).and_then(|paint| paint.follow("brush_asset_reference")))
    }

    pub fn paint_has_asset_reference(&self, scene: Handle, slot: &str) -> Result<bool> {
        Ok(self.paint_asset_reference(scene, slot)?.is_some())
    }

    pub fn paint_bind_resolved_brush(&mut self, scene: Handle, slot: &str, brush: Handle) -> Result<()> {
        let Some((paint, path)) = paint_location(self, scene, slot)? else { return Ok(()); };
        self.edit(|edit| edit.ptr(paint.key, &format!("{path}.brush"), brush.old()))
    }

    pub fn paint_set_workspace_tool(&mut self,workspace:Handle,space:i64,mode:i64,tool:&str)->Result<()>{
        self.writable(workspace)?;
        self.edit(|e|{
            let ws=e.value(workspace.key)?;
            let current=ws.list("tools").find(|t|t.int("space_type")==space&&t.int("mode")==mode);
            let key=if let Some(record)=current {
                if record.string("idname")==tool && record.string("idname_pending").is_empty(){return Ok(());}
                Key::data(workspace.owner(),record.old())
            }else{
                let last=ws.ptr("tools.last");
                let key=e.add(workspace.owner(),"bToolRef",1)?;
                e.int(key,"space_type",space)?;
                e.int(key,"mode",mode)?;
                if last==0 {e.ptr(workspace.key,"tools.first",key.old)?;}
                else{e.ptr(Key::data(workspace.owner(),last),"next",key.old)?;}
                e.ptr(workspace.key,"tools.last",key.old)?;
                e.ptr(key,"prev",last)?;
                key
            };
            e.string(key,"idname",tool)?;
            e.string(key,"idname_pending","")
        })
    }

    pub fn paint_previous_brush(&self, scene: Handle, slot: &'static str) -> Option<Handle> {
        self.doc.paint_previous_brushes.get(&(scene.old(),slot)).copied()
            .filter(|&h| self.value(h).is_ok())
    }

    pub fn paint_set_previous_brush(&mut self, scene: Handle, slot: &'static str, brush: Option<Handle>) {
        if self.paint_previous_brush(scene,slot) == brush { return; }
        let entries = std::sync::Arc::make_mut(&mut self.doc.paint_previous_brushes);
        if let Some(brush) = brush { entries.insert((scene.old(),slot),brush); }
        else { entries.remove(&(scene.old(),slot)); }
    }

    pub fn paint_set_asset_brush(
        &mut self, scene: Handle, slot: &str, brush: Option<Handle>,
        reference: Option<(i64, &str, &str)>, brush_type: Option<&str>,
    ) -> Result<()> {
        self.writable(scene)?;
        let settings = self.ptr(scene,"toolsettings")?.ok_or_else(|| ShimError::missing("paint settings"))?;
        let existing = paint_location(self,scene,slot)?;
        let record_type = match slot {
            "sculpt" => "Sculpt",
            "vpaint"|"wpaint" => "VPaint",
            "gp_paint" => "GpPaint",
            "gp_vertexpaint" => "GpVertexPaint",
            "gp_sculptpaint" => "GpSculptPaint",
            "gp_weightpaint" => "GpWeightPaint",
            "curves_sculpt" => "CurvesSculpt",
            "imapaint" => "ImagePaintSettings",
            _ => return Err(ShimError::value("unknown paint mode")),
        };
        self.edit(|edit| {
            let (paint, prefix) = match existing {
                Some((h,path)) => (h.key,path),
                None => {
                    let key=edit.add(settings.owner(),record_type,1)?;
                    edit.ptr(settings.key,slot,key.old)?;
                    (key,"paint")
                }
            };
            let owner=settings.owner();
            let replace_reference=|edit:&mut crate::dom::Edit<'_>,parent:Key,path:&str,exists:bool| {
                let old=if exists {edit.value(parent)?.follow(path)}else{None};
                if let Some(old)=old {
                    if reference.is_some_and(|(kind,library,asset)|old.int("asset_library_type")==kind
                        && old.string("asset_library_identifier")==library
                        && old.string("relative_asset_identifier")==asset) {
                        return Ok(());
                    }
                    for field in ["asset_library_identifier","relative_asset_identifier"] {
                        let addr=old.ptr(field);
                        if addr!=0 {edit.delete(Key::data(owner,addr))?;}
                    }
                    edit.delete(Key::data(owner,old.old()))?;
                }
                let address=if let Some((kind,library,asset))=reference {
                    let asset_ref=edit.add(owner,"AssetWeakReference",1)?;
                    edit.int(asset_ref,"asset_library_type",kind)?;
                    for (field,text) in [("asset_library_identifier",library),("relative_asset_identifier",asset)] {
                        if text.is_empty(){continue;}
                        let mut bytes=text.as_bytes().to_vec();
                        bytes.push(0);
                        let ptr=edit.raw(owner,&bytes)?;
                        edit.ptr(asset_ref,field,ptr.old)?;
                    }
                    asset_ref.old
                }else{0};
                edit.ptr(parent,path,address)
            };
            edit.ptr(paint,&format!("{prefix}.brush"),brush.map_or(0,|h|h.old()))?;
            replace_reference(edit,paint,&format!("{prefix}.brush_asset_reference"),existing.is_some())?;
            if reference.is_none(){return Ok(());}
            let bindings=format!("{prefix}.tool_brush_bindings");
            let Some(brush_type)=brush_type else {
                return replace_reference(edit,paint,&format!("{bindings}.main_brush_asset_reference"),existing.is_some());
            };
            let list=format!("{bindings}.active_brush_per_brush_type");
            let value=existing.map(|_|edit.value(paint)).transpose()?;
            let (binding,binding_exists)=if let Some(r)=value.and_then(|v|v.list(&list).find(|r|r.string("name")==brush_type)) {
                (Key::data(owner,r.old()),true)
            }else{
                let head=format!("{list}.first");
                let first=value.map_or(0,|v|v.ptr(&head));
                let entry=edit.add(owner,"NamedBrushAssetReference",1)?;
                let mut name=brush_type.as_bytes().to_vec();
                name.push(0);
                let text=edit.raw(owner,&name)?;
                edit.ptr(entry,"name",text.old)?;
                edit.ptr(entry,"next",first)?;
                if first==0 {edit.ptr(paint,&format!("{list}.last"),entry.old)?;}
                else{edit.ptr(Key::data(owner,first),"prev",entry.old)?;}
                edit.ptr(paint,&head,entry.old)?;
                (entry,false)
            };
            replace_reference(edit,binding,"brush_asset_reference",binding_exists)
        })
    }

    pub fn paint_clear_brush_source(&mut self, brush: Handle) -> Result<()> {
        let address = self.value(brush)?.ptr("id.library_weak_reference");
        if address == 0 { return Ok(()); }
        self.edit(|edit| {
            edit.ptr(brush.key,"id.library_weak_reference",0)?;
            edit.delete(Key::data(brush.owner(),address))
        })
    }

    pub fn paint_set_brush_unsaved(&mut self, brush: Handle, unsaved: bool) -> Result<()> {
        self.edit(|edit| edit.int(brush.key,"has_unsaved_changes",i64::from(unsaved)))
    }

    pub fn paint_set_curves_minimum_distance(&mut self, brush: Handle, distance: f32, unsaved: bool) -> Result<()> {
        self.edit(|edit| {
            let value=edit.value(brush.key)?;
            let settings=value.follow("curves_sculpt_settings").ok_or_else(|| ShimError::missing("curves brush settings"))?;
            edit.floats(Key::data(brush.owner(),settings.old()),"minimum_distance",&[distance])?;
            if unsaved { edit.int(brush.key,"has_unsaved_changes",1)?; }
            Ok(())
        })
    }

    pub fn sculpt_store_brush_radius(&mut self,scene:Handle,brush:Handle,radius:f32)->Result<()> {
        let b=self.value(brush)?;
        if b.int("unified_paint_flags")&1!=0 {
            let (h,path)=paint_location(self,scene,"sculpt")?.ok_or_else(||ShimError::missing("sculpt paint settings"))?;
            let key=format!("{path}.unified_paint_settings.unprojected_size");
            if self.value(h)?.float(&key)==radius {return Ok(());}
            return self.edit(|edit|edit.floats(h.key,&key,&[radius]));
        }
        let linked=b.ptr("id.lib")!=0;
        if b.float("unprojected_size")==radius && (!linked || b.int("has_unsaved_changes")!=0) {return Ok(());}
        self.edit(|edit|{
            edit.floats(brush.key,"unprojected_size",&[radius])?;
            if linked {edit.int(brush.key,"has_unsaved_changes",1)?;}
            Ok(())
        })
    }

    pub fn paint_scale_brush(&mut self, scene: Handle, slot: &str, brush: Handle, scalar: f32) -> Result<()> {
        let b = self.value(brush)?;
        let unified = b.int("unified_paint_flags") & 1 != 0;
        let linked = b.ptr("id.lib") != 0;
        let (h, prefix) = if unified {
            let (h, path) = paint_location(self, scene, slot)?.ok_or_else(|| ShimError::missing("paint settings"))?;
            (h, format!("{path}.unified_paint_settings."))
        } else { (brush, String::new()) };
        let size = format!("{prefix}size");
        let radius = format!("{prefix}unprojected_size");
        let value = self.value(h)?;
        let old_size = value.int(&size) as i32;
        let mut pixels = (scalar * old_size as f32) as i32;
        if pixels == old_size {
            if scalar > 1. { pixels += 1; }
            else if scalar < 1. { pixels -= 1; }
        }
        let unprojected = (value.float(&radius) * scalar).max(0.001);
        self.edit(|edit| {
            edit.int(h.key, &size, i64::from(pixels.clamp(1,1000)))?;
            edit.floats(h.key, &radius, &[unprojected])?;
            if !unified && linked { edit.int(brush.key, "has_unsaved_changes", 1)?; }
            Ok(())
        })
    }

    pub fn grease_sample_brush_color(&mut self,scene:Handle,brush:Handle,color:[f32;3])->Result<()> {
        let value=self.value(brush)?;
        let unified=value.int("unified_paint_flags")&8!=0;
        let linked=value.ptr("id.lib")!=0;
        let secondary=brush_color_srgb(value.floats("secondary_color"));
        let srgb=brush_color_srgb(color);
        let old_rgb=unified.then(||brush_color_srgb(value.floats("color")));
        if unified {
            let Some((settings,path))=paint_location(self,scene,"gp_paint")? else {return Err(ShimError::missing("paint settings"));};
            let color_key=format!("{path}.unified_paint_settings.color");
            let rgb_key=format!("{path}.unified_paint_settings.rgb");
            let secondary_key=format!("{path}.unified_paint_settings.secondary_color");
            let secondary_rgb_key=format!("{path}.unified_paint_settings.secondary_rgb");
            let ups_secondary=brush_color_srgb(self.value(settings)?.floats(&secondary_key));
            self.edit(|edit| {
                edit.floats(settings.key,&color_key,&color)?;
                edit.floats(settings.key,&rgb_key,&srgb)?;
                edit.floats(settings.key,&secondary_rgb_key,&ups_secondary)?;
                edit.floats(brush.key,"rgb",&old_rgb.expect("unified brush"))?;
                edit.floats(brush.key,"secondary_rgb",&secondary)?;
                if linked {edit.int(brush.key,"has_unsaved_changes",1)?;}
                Ok(())
            })
        }else{
            self.edit(|edit| {
                edit.floats(brush.key,"color",&color)?;
                edit.floats(brush.key,"rgb",&srgb)?;
                edit.floats(brush.key,"secondary_rgb",&secondary)?;
                if linked {edit.int(brush.key,"has_unsaved_changes",1)?;}
                Ok(())
            })
        }
    }

    pub fn grease_sample_palette(&mut self,scene:Handle,color:[f32;3])->Result<()> {
        self.writable(scene)?;
        let settings=self.ptr(scene,"toolsettings")?.ok_or_else(||ShimError::missing("paint settings"))?;
        let paint=self.ptr(settings,"gp_paint")?;
        let vertex=self.ptr(settings,"gp_vertexpaint")?;
        let palette=paint.and_then(|paint|self.value(paint).ok()?.follow("paint.palette"))
            .map(|palette|self.handle(Key::id(palette.old()))).transpose()?;
        let palette=if let Some(palette)=palette {palette}else{
            let palette=self.create(Kind::Palette,"Grease Pencil")?;
            let vertex_linked=vertex.and_then(|v|self.value(v).ok()?.follow("paint.palette")).is_some();
            self.edit(|edit| {
                let paint=if let Some(h)=paint {h.key}else{
                    let h=edit.add(settings.owner(),"GpPaint",1)?;
                    edit.ptr(settings.key,"gp_paint",h.old)?;
                    h
                };
                edit.ptr(paint,"paint.palette",palette.old())?;
                if !vertex_linked {
                    let vertex=if let Some(h)=vertex {h.key}else{
                        let h=edit.add(settings.owner(),"GpVertexPaint",1)?;
                        edit.ptr(settings.key,"gp_vertexpaint",h.old)?;
                        h
                    };
                    edit.ptr(vertex,"paint.palette",palette.old())?;
                }
                edit.int(palette.key,"id.us",if vertex_linked {1}else{2})
            })?;
            palette
        };
        self.writable(palette)?;
        let mut index=0_i64;
        let mut found=false;
        for col in self.value(palette)?.list("colors") {
            let candidate: [f32;3]=col.floats("color");
            if candidate.into_iter().zip(color).all(|(a,b)|(a-b).abs()<0.01) {
                found=true;
                break;
            }
            index+=1;
        }
        if !found {self.image_editor_add_palette_rows(palette,[(color,0.)])?;}
        self.edit(|edit|edit.int(palette.key,"active_color",index))
    }

    pub fn paint_flip_brush_colors(&mut self, scene: Handle, slot: &str, brush: Option<Handle>) -> Result<bool> {
        let linked = brush.and_then(|h| self.value(h).ok()).is_some_and(|b| b.ptr("id.lib") != 0);
        let is_local = brush.filter(|&h| self.value(h).is_ok_and(|b| b.int("unified_paint_flags") & 8 == 0));
        let (h, prefix) = if let Some(h) = is_local { (h, String::new()) }
        else {
            let Some((h, path)) = paint_location(self, scene, slot)? else { return Ok(false); };
            (h, format!("{path}.unified_paint_settings."))
        };
        let value = self.value(h)?;
        let color = format!("{prefix}color");
        let secondary = format!("{prefix}secondary_color");
        let [first, second] = [value.floats::<3>(&color), value.floats::<3>(&secondary)];
        self.edit(|edit| {
            edit.floats(h.key, &color, &second)?;
            edit.floats(h.key, &secondary, &first)?;
            edit.floats(h.key, &format!("{prefix}rgb"), &brush_color_srgb(second))?;
            edit.floats(h.key, &format!("{prefix}secondary_rgb"), &brush_color_srgb(first))?;
            if is_local.is_some() && linked { edit.int(h.key, "has_unsaved_changes", 1)?; }
            Ok(true)
        })
    }

    pub fn paint_sample_brush_color(&mut self, scene: Handle, slot: &str, brush: Option<Handle>,
                                    color: [f32; 3], palette: bool) -> Result<bool> {
        let Some((paint, path)) = paint_location(self, scene, slot)? else { return Ok(false); };
        if palette {
            let field = format!("{path}.palette");
            let existing = self.ptr(paint, &field)?;
            return self.transaction(|e| {
                let palette = match existing {
                    Some(palette) => palette,
                    None => {
                        let palette = e.create(Kind::Palette, "Palette")?;
                        // Embedded Paint pointers have no RNA setter; Blender recounts users on read.
                        e.edit(|edit| edit.ptr(paint.key, &field, palette.old()))?;
                        palette
                    }
                };
                let index = e.value(palette)?.list("colors").count() as i64;
                e.image_editor_add_palette_rows(palette, [(color, 0.)])?;
                e.edit(|edit| edit.int(palette.key,"active_color",index))?;
                Ok(true)
            });
        }
        let Some(brush) = brush else {
            if !self.paint_has_asset_reference(scene, slot)? { return Ok(false); }
            // The referenced asset brush is not loaded, so the color goes to the unified settings.
            return self.edit(|edit| {
                edit.floats(paint.key, &format!("{path}.unified_paint_settings.color"), &color)?;
                edit.floats(paint.key, &format!("{path}.unified_paint_settings.rgb"), &brush_color_srgb(color))?;
                Ok(true)
            });
        };
        let b = self.value(brush)?;
        let unified = b.int("unified_paint_flags") & 8 != 0;
        let linked = b.ptr("id.lib") != 0;
        let owner = if unified { paint } else { brush };
        let prefix = if unified { format!("{path}.unified_paint_settings.") } else { String::new() };
        self.edit(|edit| {
            edit.floats(owner.key,&format!("{prefix}color"),&color)?;
            edit.floats(owner.key,&format!("{prefix}rgb"),&brush_color_srgb(color))?;
            if linked && !unified { edit.int(brush.key,"has_unsaved_changes",1)?; }
            Ok(true)
        })
    }

    pub fn paint_offset_clone(&mut self, scene: Handle, delta: [f32;2]) -> Result<()> {
        let settings = self.ptr(scene,"toolsettings")?.ok_or_else(||ShimError::missing("no tool settings"))?;
        let path = "imapaint.clone_offset";
        let [x,y] = self.value(settings)?.floats::<2>(path);
        self.edit(|edit| edit.floats(settings.key,path,&[x+delta[0],y+delta[1]]))
    }

    pub fn paint_set_stencil(&mut self, brush: Handle, mask: bool, dimension: [f32;2], reset: bool) -> Result<()> {
        let (size, position, rotation) = if mask {
            ("mask_stencil_dimension", "mask_stencil_pos", "mask_mtex.rot")
        } else {
            ("stencil_dimension", "stencil_pos", "mtex.rot")
        };
        let linked = self.value(brush)?.ptr("id.lib") != 0;
        self.edit(|edit| {
            edit.floats(brush.key, size, &dimension)?;
            if reset {
                edit.floats(brush.key, position, &[256.;2])?;
                edit.floats(brush.key, rotation, &[0.])?;
            }
            if linked { edit.int(brush.key, "has_unsaved_changes", 1)?; }
            Ok(())
        })
    }

    pub fn paint_stencil_image(&self, brush: Handle, mask: bool) -> Result<Option<Handle>> {
        let brush = self.value(brush)?;
        let Some(texture) = brush.field(if mask { "mask_mtex" } else { "mtex" }).and_then(|mtex| mtex.follow("tex")) else { return Ok(None); };
        if texture.int("type") != 8 { return Ok(None); }
        texture.follow("ima").map(|image| self.handle(Key::id(image.old()))).transpose()
    }

    pub fn mesh_has_deform_verts(&self, object: Handle) -> Result<bool> {
        let (mesh, _) = self.mesh_and_object(object)?;
        Ok(mesh_counts(mesh)?.verts != 0 && deform_payload(mesh)?.is_some())
    }
}
