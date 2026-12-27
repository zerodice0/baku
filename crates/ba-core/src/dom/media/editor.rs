use super::{Edit, Handle, ImagePixels, Key, Kind, NativeEngine, Result, ShimError, set_image_packed_bytes_in};
use std::sync::Arc;

pub enum RenderChannel {
    Rgba(usize),
    Plane(Vec<f32>),
    Unsigned(Vec<u32>),
}

pub struct EditorRenderPass {
    pub layer:String,
    pub pass:String,
    pub view:String,
    pub pixels:Arc<ImagePixels>,
    pub channels:Vec<(String,RenderChannel)>,
    pub display_size:[u32;2],
    pub display_origin:[i32;2],
    pub data_origin:[i32;2],
    pub data:bool,
}

impl EditorRenderPass {
    pub fn select(passes:&[Self],selection:Option<[usize;3]>) -> Option<&Self> {
        let default=||passes.iter().find(|p|p.pass=="Combined").or_else(||passes.first());
        let picked=selection.and_then(|[layer,pass,view]|{
            let first_name=|i:usize|!passes[..i].iter().any(|p|p.layer==passes[i].layer);
            let layer=passes.iter().enumerate().filter(|(i,_)|first_name(*i)).nth(layer)?.1;
            let mut in_layer=passes.iter().filter(|p|p.layer==layer.layer);
            let first=in_layer.next()?;
            let picked=if pass==0 {first}else{in_layer.nth(pass-1).unwrap_or(first)};
            if view==0 {return Some(picked);}
            let view_name=passes.iter().enumerate().filter(|(i,p)|!passes[..*i].iter().any(|a|a.view==p.view))
                .nth(view).map(|(_,p)|p.view.as_str());
            Some(view_name.and_then(|name|passes.iter().find(|p|p.layer==layer.layer&&p.pass==picked.pass&&p.view==name))
                .unwrap_or(picked))
        });
        picked.or_else(default)
    }

    pub fn from_pixels(layer:String,pass:String,pixels:ImagePixels,components:&str,data:bool) -> Self {
        let display_size=[pixels.width,pixels.height];
        Self {
            layer,pass,view:String::new(),pixels:Arc::new(pixels),display_size,
            display_origin:[0,0],data_origin:[0,0],data,
            channels:components.chars().enumerate().map(|(i,c)|(c.to_string(),RenderChannel::Rgba(i))).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorImageSample {
    pub image: Handle,
    pub tile: Option<i64>,
    pub pixel: [u32;2],
    pub region_position: [f32;2],
    pub sample_size: u32,
    pub rgba: [f32;4],
    pub linear_rgb: [f32;3],
}


pub(in crate::dom) struct EditorTextureSlot {
    bytes: Vec<u8>,
    texture: Handle,
    object: Option<Handle>,
}

pub(in crate::dom) struct UvSyncSelection {
    layer: String,
    mode: u8,
    mesh: [Vec<i32>; 3],
    loops: [Vec<bool>; 3],
}

fn set_texture_slot(e: &mut Edit<'_>, owner: Key, index: usize, addr: u64) -> Result<()> {
    let header = e.file.header();
    let (width, endian) = (header.pointer_size, header.endian);
    let bytes = match endian {
        ba_blend::Endian::Little => addr.to_le_bytes(),
        ba_blend::Endian::Big => addr.to_be_bytes(),
    };
    let src = match endian {
        ba_blend::Endian::Little => &bytes[..width],
        ba_blend::Endian::Big => &bytes[8 - width..],
    };
    let dst = e.field(owner, "mtex")?.chunks_exact_mut(width).nth(index)
        .ok_or_else(|| ShimError::range("invalid texture slot index"))?;
    dst.copy_from_slice(src);
    Ok(())
}

fn texture_owner(v: ba_blend::Value<'_>) -> bool { matches!(v.ty(), "ParticleSettings" | "FreestyleLineStyle") }

fn active_texture_slot(v: ba_blend::Value<'_>) -> (usize, u64) {
    let index = v.int("texact").clamp(0, 17) as usize;
    (index, v.field("mtex").and_then(|a| a.at(index)).map_or(0, |v| v.ptr("")))
}

fn swap_slot_path(path: &str, a: usize, b: usize) -> Option<String> {
    let prefix = "texture_slots[";
    let pos = path.find(prefix)? + prefix.len();
    let end = path[pos..].find(']')? + pos;
    let old: usize = path[pos..end].parse().ok()?;
    let new = if old == a { b } else if old == b { a } else { return None; };
    Some(format!("{}{new}{}", &path[..pos], &path[end..]))
}

fn raw_fcurve_path(v: ba_blend::Value<'_>) -> &str {
    for field in ["rna_path", "rna_path_ptr"] {
        if let Some(data) = v.data(field) {
            return std::str::from_utf8(data.split(|&b| b == 0).next().unwrap_or_default()).unwrap_or_default();
        }
    }
    ""
}

impl NativeEngine {
    pub fn image_editor_sample_overlay(&self, space: Handle) -> Option<EditorImageSample> {
        let sample = self.editor_clipboard.image_sample.get(&space)?;
        (self.ptr(space,"image").ok().flatten() == Some(sample.image)).then_some(*sample)
    }

    pub fn set_image_editor_sample_overlay(&mut self, space: Handle, sample: Option<EditorImageSample>) {
        if let Some(sample) = sample {
            Arc::make_mut(&mut self.editor_clipboard.image_sample).insert(space,sample);
        } else if self.editor_clipboard.image_sample.contains_key(&space) {
            Arc::make_mut(&mut self.editor_clipboard.image_sample).remove(&space);
        }
    }

    pub fn image_editor_set_views(&mut self,image:Handle,views:&[(String,String)],enabled:bool) -> Result<()> {
        self.writable(image)?;
        let src=self.value(image)?;
        let flags=(src.int("flag") & !(1<<14)) | (i64::from(enabled)<<14);
        let old:Vec<_>=src.list("views").map(|v|Key::data(image.owner(),v.old())).collect();
        self.edit(|e|{
            let mut first=0;
            let mut prev=None::<Key>;
            for (name,path) in views {
                let row=e.add(image.owner(),"ImageView",1)?;
                e.string(row,"name",super::fit_path(name,63))?;
                e.string(row,"filepath",super::fit_path(path,1023))?;
                if let Some(prev)=prev { e.ptr(prev,"next",row.old)?;e.ptr(row,"prev",prev.old)?; }
                else { first=row.old; }
                prev=Some(row);
            }
            e.ptr(image.key,"views.first",first)?;
            e.ptr(image.key,"views.last",prev.map_or(0,|row|row.old))?;
            e.int(image.key,"flag",flags)?;
            e.int(image.key,"views_format",0)?;
            for row in old { e.delete(row)?; }
            Ok(())
        })
    }

    pub fn image_editor_set_stereo(&mut self,image:Handle,format:[i64;4]) -> Result<()> {
        self.writable(image)?;
        let v=self.value(image)?;
        let flags=v.int("flag")|(1<<14);
        let slot=v.ptr("stereo3d_format");
        self.edit(|e|{
            let key=if slot==0 {
                let key=e.add(image.owner(),"Stereo3dFormat",1)?;
                e.ptr(image.key,"stereo3d_format",key.old)?;
                key
            }else{Key::data(image.owner(),slot)};
            for (field,value) in ["display_mode","flag","anaglyph_type","interlace_type"].into_iter().zip(format) {
                e.int(key,field,value)?;
            }
            e.int(image.key,"flag",flags)?;
            e.int(image.key,"views_format",1)
        })?;
        self.apidata_image_buffers_free(image)
    }

    pub fn image_editor_replace_empty(&mut self,image:Handle) -> Result<()> {
        self.image_editor_clear_sequence(image);
        self.apidata_image_buffers_free(image)?;
        self.set_image_external_meta(image, "", 0, 0)
    }

    pub fn image_editor_set_projection(&mut self, image: Handle) {
        self.editor_clipboard.image_projection = Some(image);
    }

    pub fn image_editor_projection(&self) -> Option<Handle> {
        self.editor_clipboard.image_projection.filter(|&image| self.value(image).is_ok())
    }

    pub fn image_editor_compositor_viewer(&mut self) -> Result<(Handle, bool)> {
        let existing = self.document().ids("IM")
            .find(|image| image.int("source") == 5 && image.int("type") == 5)
            .map(|image| image.old());
        if let Some(image) = existing {
            return Ok((self.handle(Key::id(image))?, false));
        }
        let image = self.create(Kind::Image, "Viewer Node")?;
        self.edit(|e| {
            e.int(image.key, "source", 5)?;
            e.int(image.key, "type", 5)?;
            Ok(())
        })?;
        Ok((image, true))
    }

    pub fn image_editor_new_render_result(&mut self) -> Result<Handle> {
        let image = self.create(super::super::Kind::Image,"Render Result")?;
        self.edit(|e| {
            e.int(image.key,"source",5)?;
            e.int(image.key,"type",4)?;
            Ok(())
        })?;
        self.image_editor_render_slot(image,"ADD",false)?;
        Ok(image)
    }

    pub fn image_editor_record_render(&mut self,out:&mut super::super::render::RenderOutput,mut passes:Vec<EditorRenderPass>) -> Result<()> {
        let scene = self.active_scene()?;
        let width = out.width as usize;
        if width == 0 { return Ok(()); }
        if !passes.iter().any(|p|p.pass=="Combined") {
            let height=out.height as usize;
            let float=out.linear.len()==width*height;
            let rgba=if float {
                let mut pixels=std::mem::take(&mut out.linear);
                for y in 0..height/2 {
                    let (lower,upper)=pixels.split_at_mut((height-1-y)*width);
                    lower[y*width..(y+1)*width].swap_with_slice(&mut upper[..width]);
                }
                pixels.into_flattened()
            } else {
                out.rgba.chunks_exact(width*4).rev().flat_map(|row|row.iter().map(|&c|f32::from(c)/255.)).collect()
            };
            let mut pixels=ImagePixels::new(out.width,out.height,rgba)?;
            pixels.depth=if float {128} else {32};
            let layer=self.view_layer().ok().and_then(|h|self.value(h).ok()).map_or_else(String::new,|v|v.string("name").to_owned());
            passes.insert(0,EditorRenderPass::from_pixels(layer,"Combined".into(),pixels,"RGBA",false));
        }
        let passes=Arc::from(passes);
        let viewer = self.items(super::super::Kind::Image).into_iter()
            .find(|&image| self.value(image).is_ok_and(|v|v.int("source")==5 && v.int("type")==4));
        if let Some(image) = viewer {
            let v = self.value(image)?;
            let slot = v.int("render_slot");
            if v.int("last_render_slot") != slot { self.edit(|e|e.int(image.key,"last_render_slot",slot))?; }
            Arc::make_mut(&mut self.editor_clipboard.image_render_cache).insert((image,slot),passes);
        } else {
            Arc::make_mut(&mut self.editor_clipboard.pending_live_render).insert(scene,passes);
        }
        Ok(())
    }

    pub fn image_editor_attach_live_render(&mut self,image:Handle,scene:Handle) -> Result<()> {
        if self.editor_clipboard.pending_live_render.contains_key(&scene)
            && let Some(passes) = Arc::make_mut(&mut self.editor_clipboard.pending_live_render).remove(&scene)
        {
            let slot=self.value(image)?.int("last_render_slot");
            Arc::make_mut(&mut self.editor_clipboard.image_render_cache).insert((image,slot),passes);
        }
        Ok(())
    }

    pub fn image_editor_cache_render(&mut self,image:Handle,passes:Vec<EditorRenderPass>) -> Result<()> {
        let raw=self.value(image)?;
        let slot=if raw.int("source")==5 {raw.int("last_render_slot")}else{0};
        Arc::make_mut(&mut self.editor_clipboard.image_render_cache).insert((image,slot),Arc::from(passes));
        Ok(())
    }

    pub fn image_editor_file_type(&mut self,image:Handle,multilayer:bool) -> Result<()> {
        self.writable(image)?;
        let kind=i64::from(multilayer);
        if self.value(image)?.int("type")!=kind {
            self.edit(|e|e.int(image.key,"type",kind))?;
        }
        if !multilayer {self.image_editor_clear_file_passes(image);}
        Ok(())
    }

    pub fn image_editor_clear_file_passes(&mut self,image:Handle) {
        if self.editor_clipboard.image_render_cache.contains_key(&(image,0)){
            Arc::make_mut(&mut self.editor_clipboard.image_render_cache).remove(&(image,0));
        }
    }

    pub fn image_editor_file_size(&mut self,image:Handle,[w,h]:[u32;2]) -> Result<()> {
        self.writable(image)?;
        self.edit(|e|{
            e.int(image.key,"gen_x",i64::from(w))?;
            e.int(image.key,"gen_y",i64::from(h))
        })
    }

    pub fn image_editor_render_passes(&self,image:Handle) -> Option<&[EditorRenderPass]> {
        let raw=self.value(image).ok()?;
        let slot=if raw.int("source")==5 {raw.int("render_slot")}else{0};
        self.editor_clipboard.image_render_cache.get(&(image,slot)).map(AsRef::as_ref)
    }

    pub fn image_editor_render_pixels(&self, image: Handle, selection: Option<[usize;3]>) -> Option<Arc<ImagePixels>> {
        EditorRenderPass::select(self.image_editor_render_passes(image)?,selection).map(|p|Arc::clone(&p.pixels))
    }

    pub fn image_editor_uv_sync(&self, mesh: Handle, layer: &str, mode: u8, flags: &[Vec<i32>; 3]) -> Option<&[Vec<bool>; 3]> {
        let state = self.editor_clipboard.uv_sync.get(&mesh)?;
        (state.layer == layer && state.mode == mode && state.mesh == *flags).then_some(&state.loops)
    }

    pub fn image_editor_store_uv_sync(&mut self, mesh: Handle, layer: String, mode: u8, flags: [Vec<i32>; 3], loops: [Vec<bool>; 3]) {
        Arc::make_mut(&mut self.editor_clipboard.uv_sync)
            .insert(mesh, Arc::new(UvSyncSelection { layer, mode, mesh: flags, loops }));
    }

    pub fn image_editor_clear_uv_sync(&mut self, mesh: Handle) {
        if self.editor_clipboard.uv_sync.contains_key(&mesh) {
            Arc::make_mut(&mut self.editor_clipboard.uv_sync).remove(&mesh);
        }
    }

    pub fn image_editor_uv_select_threshold(&mut self, settings: Handle, threshold: f32) -> Result<()> {
        self.writable(settings)?;
        if self.value(settings)?.ty() != "ToolSettings" { return Err(ShimError::value("expected ToolSettings")); }
        self.edit(|e| e.floats(settings.key, "select_thresh", &[threshold]))
    }

    pub fn uv_editor_active_loop(&self, mesh: Handle, edge: bool) -> Option<usize> {
        self.editor_clipboard.uv_active.get(&mesh)?[usize::from(edge)]
    }

    pub fn set_uv_editor_active_loop(&mut self, mesh: Handle, edge: bool, index: usize) {
        Arc::make_mut(&mut self.editor_clipboard.uv_active).entry(mesh).or_default()[usize::from(edge)] = Some(index);
    }

    pub fn image_editor_add_tiles(&mut self, image: Handle, numbers: std::ops::RangeInclusive<i64>, label: &str, fill: Option<([i32; 2], i64, [f32; 4], bool, bool)>) -> Result<bool> {
        self.writable(image)?;
        let v = self.value(image)?;
        if v.int("source") != 6 { return Err(ShimError::value("image is not tiled")); }
        let mut rows: Vec<_> = v.list("tiles").map(|t| (t.int("tile_number"), Key::data(image.owner(), t.old()))).collect();
        rows.sort_unstable_by_key(|r| r.0);
        let new: Vec<_> = numbers.filter(|n| rows.binary_search_by_key(n, |r| r.0).is_err()).collect();
        if new.is_empty() { return Ok(false); }
        let active = *new.last().unwrap();
        self.edit(|e| {
            for number in new {
                let tile = e.add(image.owner(), "ImageTile", 1)?;
                e.int(tile, "tile_number", number)?;
                e.string(tile, "label", super::fit_path(label, 63))?;
                if let Some((size, kind, color, float, alpha)) = fill {
                    e.int(tile, "gen_x", i64::from(size[0]))?;
                    e.int(tile, "gen_y", i64::from(size[1]))?;
                    e.int(tile, "gen_type", kind)?;
                    e.int(tile, "gen_flag", 2 | i64::from(float))?;
                    e.int(tile, "gen_depth", if alpha { 32 } else { 24 })?;
                    e.floats(tile, "gen_color", &color)?;
                }
                rows.push((number, tile));
            }
            rows.sort_unstable_by_key(|r| r.0);
            for (i, (_, tile)) in rows.iter().enumerate() {
                e.ptr(*tile, "prev", i.checked_sub(1).map_or(0, |i| rows[i].1.old))?;
                e.ptr(*tile, "next", rows.get(i + 1).map_or(0, |r| r.1.old))?;
            }
            e.ptr(image.key, "tiles.first", rows[0].1.old)?;
            e.ptr(image.key, "tiles.last", rows.last().unwrap().1.old)?;
            e.int(image.key, "active_tile_index", rows.binary_search_by_key(&active, |r| r.0).unwrap() as i64)
        })?;
        Ok(true)
    }

    pub fn image_editor_sample_line(&mut self, space: Handle, points: [f32; 4], data: &[[f32; 256]; 5]) -> Result<()> {
        self.writable(space)?;
        let mode = self.value(space)?.int("sample_line_hist.flag");
        self.edit(|e| {
            e.int(space.key, "sample_line_hist.flag", mode | 2)?;
            e.int(space.key, "sample_line_hist.channels", 3)?;
            e.int(space.key, "sample_line_hist.x_resolution", 256)?;
            e.floats(space.key, "sample_line_hist.xmax", &[1.])?;
            e.floats(space.key, "sample_line_hist.ymax", &[1.])?;
            // A line through an unlaid-out region has no coordinates to keep.
            if points.iter().all(|v| v.is_finite()) { e.floats(space.key, "sample_line_hist.co", &points)?; }
            for (path, values) in ["sample_line_hist.data_luma", "sample_line_hist.data_r", "sample_line_hist.data_g", "sample_line_hist.data_b", "sample_line_hist.data_a"].into_iter().zip(data) {
                e.floats(space.key, path, values)?;
            }
            Ok(())
        })
    }

    pub fn image_editor_curve_point(&mut self, scene: Handle, white: bool, rgb: [f32; 3]) -> Result<bool> {
        self.writable(scene)?;
        let v = self.value(scene)?;
        let Some(curve) = v.follow("view_settings.curve_mapping") else { return Ok(false); };
        let key = Key::data(scene.owner(), curve.old());
        let mut b = curve.floats::<3>("black");
        let mut w = curve.floats::<3>("white");
        if white { w = rgb; } else { b = rgb; }
        let rev = curve.int("changed_timestamp");
        let mult = std::array::from_fn::<_, 3, _>(|i| (w[i] - b[i]).max(1e-5).recip());
        self.edit(|e| {
            e.floats(key, if white { "white" } else { "black" }, &rgb)?;
            e.floats(key, "bwmul", &mult)?;
            e.int(key, "changed_timestamp", i64::from((rev as i32).wrapping_add(1)))
        })?;
        Ok(true)
    }

    pub fn image_editor_add_palette_rows(&mut self, palette: Handle, colors: impl IntoIterator<Item = ([f32; 3], f32)>) -> Result<()> {
        self.writable(palette)?;
        if self.value(palette)?.ty() != "Palette" { return Err(ShimError::value("expected a Palette")); }
        self.edit(|e| {
            for (color, value) in colors {
                let item = e.add(palette.owner(), "PaletteColor", 1)?;
                e.floats(item, "color", &color)?;
                e.floats(item, "value", &[value])?;
                e.push(palette.key, "colors", item)?;
            }
            Ok(())
        })
    }

    pub fn image_editor_join_palette(&mut self, target: Handle, source: Handle) -> Result<()> {
        if target == source { return Err(ShimError::value("cannot join a palette to itself")); }
        self.writable(source)?;
        let colors = self.value(source)?.list("colors")
            .map(|c| (c.floats::<3>("color"), c.float("value"))).collect::<Vec<_>>();
        if colors.is_empty() { return Ok(()); }
        self.image_editor_add_palette_rows(target, colors)?;
        self.apidata_palette_color(source, "clear", None)?;
        Ok(())
    }

    pub fn image_editor_copy_texture_slot(&mut self, owner: Handle) -> Result<bool> {
        let v = self.value(owner)?;
        if !texture_owner(v) { return Ok(false); }
        let (_, slot) = active_texture_slot(v);
        let data = if slot == 0 { None } else {
            let v = self.value(self.handle(Key::data(owner.owner(), slot))?)?;
            let tex = v.ptr("tex");
            if tex == 0 { None } else {
                Some(Arc::new(EditorTextureSlot {
                    bytes: v.bytes().to_vec(),
                    texture: self.handle(Key::id(tex))?,
                    object: (v.ptr("object") != 0).then(|| self.handle(Key::id(v.ptr("object")))).transpose()?,
                }))
            }
        };
        self.editor_clipboard.texture = data;
        Ok(true)
    }

    pub fn image_editor_paste_texture_slot(&mut self, owner: Handle) -> Result<bool> {
        self.writable(owner)?;
        let v = self.value(owner)?;
        if !texture_owner(v) { return Ok(false); }
        let Some(clip) = self.editor_clipboard.texture.clone() else { return Ok(false); };
        let tex = self.value(clip.texture).is_ok().then_some(clip.texture);
        let object = clip.object.filter(|&h| self.value(h).is_ok());
        let (index, slot) = active_texture_slot(v);
        self.edit(|e| {
            let slot = if slot == 0 {
                let new = e.add(owner.owner(), "MTex", 1)?;
                set_texture_slot(e, owner.key, index, new.old)?;
                new
            } else { Key::data(owner.owner(), slot) };
            let old = e.value(slot)?.ptr("tex");
            if old != 0 && tex.is_none_or(|h| h.old() != old) {
                let id = Key::id(old);
                let users = e.value(id)?.int("id.us");
                e.int(id, "id.us", users.saturating_sub(1).max(0))?;
            }
            if let Some(h) = tex.filter(|h| old != h.old()) {
                let users = e.value(h.key)?.int("id.us");
                e.int(h.key, "id.us", users + 1)?;
            }
            let bytes = e.bytes_mut(slot)?;
            if bytes.len() != clip.bytes.len() { return Err(ShimError::value("incompatible texture slot data")); }
            bytes.copy_from_slice(&clip.bytes);
            e.ptr(slot, "tex", tex.map_or(0, |h| h.old()))?;
            e.ptr(slot, "object", object.map_or(0, |h| h.old()))
        })?;
        Ok(true)
    }

    pub fn image_editor_move_texture_slot(&mut self, owner: Handle, direction: i64) -> Result<bool> {
        self.writable(owner)?;
        let v = self.value(owner)?;
        if !texture_owner(v) { return Ok(false); }
        let (a, from) = active_texture_slot(v);
        let b = a as i64 + direction;
        if !(0..18).contains(&b) { return Ok(true); }
        let to = v.field("mtex").and_then(|a| a.at(b as usize)).map_or(0, |v| v.ptr(""));
        let remap = |path: &str| swap_slot_path(path, a, b as usize);
        let mut curves = std::collections::HashMap::new();
        if let Some(adt) = v.follow("adt") {
            let mut actions = std::collections::HashSet::new();
            actions.extend([("action", "slot_handle"), ("tmpact", "tmp_slot_handle")].into_iter()
                .filter_map(|(act, slot)| adt.follow(act).map(|v| (v.old(), adt.int(slot) as i32))));
            let mut strips = Vec::new();
            for track in adt.list("nla_tracks") { strips.extend(track.list("strips")); }
            let mut visited = std::collections::HashSet::new();
            while let Some(strip) = strips.pop() {
                if !visited.insert(strip.old()) { continue; }
                if let Some(action) = strip.follow("act") {
                    actions.insert((action.old(), strip.int("action_slot_handle") as i32));
                }
                strips.extend(strip.list("strips"));
            }
            for (addr, slot) in actions {
                let Some(act) = v.get(addr).and_then(ba_blend::rig::action) else { continue; };
                let mut add = |f: &ba_blend::rig::FCurve| -> Result<()> {
                    if let Some(path) = remap(&f.rna_path) {
                        curves.insert(self.handle(Key::data(addr, f.old))?, path);
                    }
                    Ok(())
                };
                if act.layers.is_empty() { for f in &act.fcurves { add(f)?; } }
                else if slot != 0 { for f in act.slot_fcurves(slot) { add(f)?; } }
            }
            for curve in adt.list("drivers") {
                if let Some(path) = remap(raw_fcurve_path(curve)) {
                    curves.insert(self.handle(Key::data(owner.owner(), curve.old()))?, path);
                }
            }
        }
        let doc = self.document();
        let mut target_paths = Vec::new();
        let mut block_owner = 0;
        for block in doc.blocks() {
            if block.code != *b"DATA" {
                block_owner = block.old;
                continue;
            }
            let Some(var) = doc.get(block.old).filter(|v| v.ty() == "DriverVar") else { continue; };
            let Some(targets) = var.field("targets") else { continue; };
            let nr = if var.field("num_targets").is_some() { var.int("num_targets").max(0) as usize }
                else if matches!(var.int("type"), 1 | 2) { 2 } else { 1 };
            for i in 0..nr {
                if let Some(target) = targets.at(i).filter(|v| v.ptr("id") == owner.old())
                    && let Some(data) = target.data("rna_path")
                    && let Ok(path) = std::str::from_utf8(data.split(|&b| b == 0).next().unwrap_or_default())
                    && let Some(path) = remap(path) {
                    target_paths.push((self.handle(Key::data(block_owner, var.old()))?, i, path));
                }
            }
        }
        self.transaction(|this| {
            for (curve, path) in curves { this.fcurve_set_path(curve, &path)?; }
            for (var, i, path) in target_paths { this.driver_set_target_path(var, i, &path)?; }
            this.edit(|e| {
                set_texture_slot(e, owner.key, a, to)?;
                set_texture_slot(e, owner.key, b as usize, from)?;
                e.int(owner.key, "texact", b)
            })
        })?;
        Ok(true)
    }

    pub fn image_editor_place_cursor(&mut self, space: Handle, cursor: [f32;2]) -> Result<()> {
        self.writable(space)?;
        self.edit(|e|e.floats(space.key,"cursor",&cursor))
    }

    pub fn image_editor_view_transform(&self, space: Handle) -> Result<[f32;3]> {
        let v=self.value(space)?;
        if v.ty()!="SpaceImage" {return Err(ShimError::value("expected an Image Editor space"));}
        Ok([v.float("zoom"),v.float("xof"),v.float("yof")])
    }

    pub fn image_editor_set_view(&mut self, space: Handle, region: Option<Handle>, zoom: f32, offset: [f32; 2], dimensions: [f32; 2], cursor: Option<[f32; 2]>) -> Result<()> {
        self.image_editor_store_view(space,region,zoom,offset,dimensions,cursor,None)
    }

    pub fn image_editor_set_canvas_view(&mut self, space: Handle, zoom: f32, offset: [f32;2], dimensions:[f32;2], size:[i64;2]) -> Result<()> {
        if !zoom.is_finite()||zoom<=0.||dimensions.iter().any(|&v|!v.is_finite()||v<=0.)
            ||offset.iter().any(|&v|!v.is_finite())||size.iter().any(|&v|v<=0) {
            return Err(ShimError::range("image editor canvas view"));
        }
        let region=self.screen_space_window_region(space)?;
        self.image_editor_store_view(space,region,zoom,offset,dimensions,None,Some(size))
    }

    fn image_editor_store_view(&mut self, space: Handle, region: Option<Handle>, zoom: f32, offset: [f32; 2], dimensions: [f32; 2], cursor: Option<[f32; 2]>, size:Option<[i64;2]>) -> Result<()> {
        self.writable(space)?;
        let same=self.image_editor_view_transform(space)?==[zoom,offset[0],offset[1]]
            &&cursor.is_none_or(|p|self.value(space).is_ok_and(|v|p==v.floats("cursor")));
        let region = region.map(|h| self.value(h).map(|r| (h, r))).transpose()?
            .filter(|(_,r)| r.ty() == "ARegion" && r.int("regiontype") == 0);
        if same&&region.is_none_or(|(_,r)| {
            let mask=[r.int("v2d.mask.xmax"),r.int("v2d.mask.ymax")];
            mask.iter().all(|&v|v>0)&&size.is_none_or(|size|size==mask)
                && (size.is_none()||dimensions==[r.float("v2d.tot.xmax"),r.float("v2d.tot.ymax")])
        }){return Ok(());}
        let region=region
            .map(|(h,r)| (h,size.unwrap_or_else(||[
                r.int("winrct.xmax")-r.int("winrct.xmin")+1,
                r.int("winrct.ymax")-r.int("winrct.ymin")+1,
            ])))
            .filter(|(_,win)| win.iter().all(|&n| n > 0));
        let stage=|e:&mut Edit<'_>| {
            e.floats(space.key, "zoom", &[zoom])?;
            e.floats(space.key, "xof", &offset[..1])?;
            e.floats(space.key, "yof", &offset[1..])?;
            if let Some(p) = cursor { e.floats(space.key, "cursor", &p)?; }
            if let Some((region,window)) = region {
                const TOTAL: [[&str;2];2] = [["v2d.tot.xmin","v2d.tot.xmax"],["v2d.tot.ymin","v2d.tot.ymax"]];
                const MASK: [[&str;2];2] = [["v2d.mask.xmin","v2d.mask.xmax"],["v2d.mask.ymin","v2d.mask.ymax"]];
                const VIEW: [[&str;2];2] = [["v2d.cur.xmin","v2d.cur.xmax"],["v2d.cur.ymin","v2d.cur.ymax"]];
                for a in 0..2 {
                    let w = window[a] as f32;
                    let d = dimensions[a];
                    let span = w / zoom;
                    let start = (d - span) * 0.5 + offset[a] + 0.5 - f32::EPSILON * 10_000.;
                    e.floats(region.key,TOTAL[a][0],&[0.])?;
                    e.floats(region.key,TOTAL[a][1],&[d])?;
                    e.int(region.key,MASK[a][0],0)?;
                    e.int(region.key,MASK[a][1],window[a])?;
                    e.floats(region.key,VIEW[a][0],&[start/d])?;
                    e.floats(region.key,VIEW[a][1],&[(start+span)/d])?;
                }
            }
            Ok(())
        };
        if size.is_some(){self.edit_layout_state(stage)}else{self.edit(stage)}
    }

    pub fn image_editor_set_user(&mut self, owner: Handle, image: Handle, scene: Handle, frames: i32, offset: i32, frame: i32) -> Result<()> {
        self.writable(owner)?;
        let v = self.value(owner)?;
        let is_editor = v.ty() == "SpaceImage";
        let mode = v.int("mode");
        let old_image = v.ptr("image");
        let iv = self.value(image)?;
        if iv.ty() != "Image" { return Err(ShimError::value("expected an Image")); }
        let image_type = iv.int("type");
        let previous_rev = self.authored_rev();
        if !is_editor { self.set_ptr(owner, "image", Some(image))?; }
        self.edit(|e| {
            if is_editor {
                e.ptr(owner.key, "image", image.old())?;
                if old_image != image.old() {
                    if mode == 3 { e.int(owner.key, "pin", 1)?; }
                    if mode == 1 && matches!(image_type, 4 | 5) { e.int(owner.key, "mode", 0)?; }
                    e.floats(owner.key, "xof", &[0.])?;
                    e.floats(owner.key, "yof", &[0.])?;
                    e.floats(owner.key, "zoom", &[1.])?;
                }
                let users = e.value(image.key)?.int("id.us");
                if users <= 0 { e.int(image.key, "id.us", 1)?; }
            }
            e.ptr(owner.key, "iuser.scene", scene.old())?;
            e.int(owner.key, "iuser.frames", i64::from(frames))?;
            e.int(owner.key, "iuser.offset", i64::from(offset))?;
            e.int(owner.key, "iuser.sfra", 1)?;
            e.int(owner.key, "iuser.framenr", i64::from(frame))?;
            for path in ["iuser.multi_index", "iuser.layer", "iuser.pass", "iuser.view"] { e.int(owner.key, path, 0)?; }
            Ok(())
        })?;
        self.retain_image_user_pixels(image, previous_rev);
        Ok(())
    }

    pub fn image_editor_set_border(&mut self, scene: Handle, border: Option<[f32; 4]>, reset: bool) -> Result<()> {
        self.writable(scene)?;
        let mode = self.value(scene)?.int("r.mode");
        self.edit(|e| {
            if let Some(r) = border.or_else(|| reset.then_some([0., 1., 0., 1.])) {
                for (field, n) in ["r.border.xmin", "r.border.xmax", "r.border.ymin", "r.border.ymax"].into_iter().zip(r) {
                    e.floats(scene.key, field, &[n])?;
                }
            }
            e.int(scene.key, "r.mode", (mode & !(1 << 9)) | (i64::from(border.is_some()) << 9))
        })
    }

    pub fn uv_editor_pack_margin(&mut self,tool:Handle,margin:f32) -> Result<()> {
        self.writable(tool)?;
        self.edit(|e|e.floats(tool.key,"uvcalc_margin",&[margin]))
    }

    pub fn uv_editor_custom_region(&mut self, tool: Handle, bounds: [f32; 4]) -> Result<()> {
        self.writable(tool)?;
        let flags = self.value(tool)?.int("uv_flag");
        self.edit(|e| {
            // Blender enables the region even when it could not map its bounds.
            for (field, n) in ["uv_custom_region.xmin", "uv_custom_region.xmax", "uv_custom_region.ymin", "uv_custom_region.ymax"].into_iter().zip(bounds) {
                if n.is_finite() { e.floats(tool.key, field, &[n])?; }
            }
            e.int(tool.key, "uv_flag", flags | 8)
        })
    }

    pub fn image_editor_clipboard(&self) -> Option<Arc<ImagePixels>> {
        self.editor_clipboard.image.clone()
    }

    pub fn image_editor_copy(&mut self, pixels: Arc<ImagePixels>) {
        self.editor_clipboard.image = Some(pixels);
    }

    pub fn image_editor_store_pixels(&mut self, image: Handle, tile: Option<i64>, bytes: &[u8]) -> Result<()> {
        self.writable(image)?;
        let path = self.image_filepath(image)?;
        let v = self.value(image)?;
        let source = v.int("source");
        if let Some(n) = tile {
            if source != 6 || !v.list("tiles").any(|v| v.int("tile_number") == n) {
                return Err(ShimError::value("image tile does not exist"));
            }
        }
        let unpacked = v.ptr("packedfiles.first") == 0 && v.ptr("packedfile") == 0;
        let ephemeral = unpacked || self.image_is_ephemeral_packed(image);
        self.edit(|e| {
            set_image_packed_bytes_in(e, image.key, bytes, &path, tile)?;
            if tile.is_none() && source != 1 { e.int(image.key, "source", source)?; }
            Ok(())
        })?;
        self.apidata_image_evict(image);
        self.image_mark_painted(image, ephemeral);
        Ok(())
    }

    pub fn image_editor_discard_packed_files(&mut self,image:Handle) -> Result<()> {
        let v=self.value(image)?;
        if v.ptr("packedfile")!=0 || v.ptr("packedfiles.first")!=0 {
            self.writable(image)?;
            self.edit(|e|super::remove_image_packs(e,image.key,None))?;
            self.apidata_image_evict(image);
        }
        Ok(())
    }

    pub fn image_editor_finish_save(&mut self, image: Handle, filepath: &str, unpack: bool) -> Result<()> {
        self.writable(image)?;
        let unpack = unpack || self.image_is_ephemeral_packed(image);
        let raw = self.value(image)?;
        let generated = raw.int("source") == 4;
        let tiled = raw.int("source") == 6;
        let generated_tiles = if tiled {
            raw.list("tiles").filter(|t| t.int("gen_flag") & 2 != 0).map(|t| (Key::data(image.owner(), t.old()), t.int("gen_flag") & !2)).collect::<Vec<_>>()
        } else { Vec::new() };
        self.edit(|e| {
            if unpack { super::remove_image_packs(e, image.key, None)?; }
            if generated { e.int(image.key, "source", 1)?; }
            for (tile, flags) in generated_tiles { e.int(tile, "gen_flag", flags)?; }
            super::write_path_in_edit(e, image.key, image.old(), "Image", filepath)
        })?;
        self.image_clear_dirty(image, true);
        self.apidata_image_evict(image);
        Ok(())
    }

    pub fn image_editor_movie_length(&mut self, owner: Handle, frames: i64, frame: i64) -> Result<()> {
        self.writable(owner)?;
        self.edit(|e| {
            e.int(owner.key, "iuser.frames", frames)?;
            e.int(owner.key, "iuser.framenr", frame)
        })
    }

    pub fn image_editor_sequence_source(&mut self, image: Handle, first: i64) -> Result<()> {
        self.writable(image)?;
        self.edit(|e| {
            e.int(image.key, "source", 2)?;
            e.int(image.key, "lastframe", first)
        })
    }

    pub fn image_editor_sequence_get(&self, image: Handle, frame: i64) -> Option<Arc<ImagePixels>> {
        self.editor_clipboard.image_sequence.get(&image)?.get(&frame).cloned()
    }

    pub fn image_editor_store_sequence_frame(&mut self, image: Handle, frame: i64, pixels: Arc<ImagePixels>) -> Result<()> {
        self.writable(image)?;
        Arc::make_mut(&mut self.editor_clipboard.image_sequence).entry(image).or_default().insert(frame, pixels);
        self.image_mark_painted(image, false);
        Ok(())
    }

    pub fn image_editor_sequence_frames(&self, image: Handle) -> Vec<(i64, Arc<ImagePixels>)> {
        self.editor_clipboard.image_sequence.get(&image).into_iter().flatten()
            .map(|(&i, px)| (i, Arc::clone(px))).collect()
    }

    pub fn image_editor_clear_sequence(&mut self, image: Handle) {
        if self.editor_clipboard.image_sequence.contains_key(&image) {
            Arc::make_mut(&mut self.editor_clipboard.image_sequence).remove(&image);
            self.image_clear_dirty(image, false);
            self.apidata_image_evict(image);
        }
    }

    pub fn image_editor_set_tile_index(&mut self, image: Handle, index: i64) -> Result<()> {
        self.writable(image)?;
        self.edit(|e| e.int(image.key, "active_tile_index", index))
    }

    pub fn image_editor_set_tile_number(&mut self, image: Handle, index: usize, number: i64) -> Result<()> {
        self.writable(image)?;
        let tile = self.value(image)?.list("tiles").nth(index)
            .ok_or_else(|| ShimError::missing("image tile missing"))?.old();
        self.edit(|e| e.int(Key::data(image.owner(), tile), "tile_number", number))
    }

    pub fn image_editor_render_slot(&mut self, image: Handle, operation: &str, has_scene: bool) -> Result<bool> {
        self.writable(image)?;
        let v = self.value(image)?;
        if v.int("type") != 4 { return Err(ShimError::value("expected Render Result")); }
        let n = v.list("renderslots").count() as i64;
        let current = v.int("render_slot");
        let last = v.int("last_render_slot");
        match operation {
            "ADD" => {
                self.edit(|e| {
                    let slot = e.add(image.owner(), "RenderSlot", 1)?;
                    e.string(slot, "name", &format!("Slot {}", n + 1))?;
                    e.push(image.key, "renderslots", slot)?;
                    e.int(image.key, "render_slot", n)
                })?;
                Ok(true)
            }
            "REMOVE" => {
                if n <= 1 || current < 0 || current >= n || (current == last && !has_scene) { return Ok(false); }
                let slot = Key::data(image.owner(), v.list("renderslots").nth(current as usize).unwrap().old());
                let active = current.min(n - 2);
                let new_last = if last == current { active } else { last - i64::from(last > current) };
                self.edit(|e| {
                    e.unlink(image.key, "renderslots", slot)?;
                    e.delete(slot)?;
                    e.int(image.key, "render_slot", active)?;
                    e.int(image.key, "last_render_slot", new_last)
                })?;
                let cache = Arc::make_mut(&mut self.editor_clipboard.image_render_cache);
                cache.remove(&(image,current));
                for slot in current+1..n {
                    if let Some(passes) = cache.remove(&(image,slot)) { cache.insert((image,slot-1),passes); }
                }
                Ok(true)
            }
            "CLEAR" => {
                let Some(slot) = usize::try_from(current).ok().and_then(|i| v.list("renderslots").nth(i)) else { return Ok(false); };
                let cached = self.editor_clipboard.image_render_cache.contains_key(&(image,current));
                if current == last && (!has_scene || !cached) { return Ok(false); }
                let key = Key::data(image.owner(), slot.old());
                if slot.ptr("render") != 0 { self.edit(|e| e.ptr(key, "render", 0))?; }
                if cached { Arc::make_mut(&mut self.editor_clipboard.image_render_cache).remove(&(image,current)); }
                Ok(true)
            }
            "NEXT" | "PREVIOUS" => {
                if n == 0 { return Ok(false); }
                let direction = if operation == "NEXT" { 1 } else { -1 };
                let scan = (1..n).map(|i| (current + direction * i).rem_euclid(n));
                let slot = scan.into_iter().find(|&i| i == last || self.editor_clipboard.image_render_cache.contains_key(&(image,i))
                    || v.list("renderslots").nth(i as usize).is_some_and(|s| s.ptr("render") != 0));
                let next = slot.unwrap_or_else(|| if n == 1 || current == 1 { 0 } else { 1 });
                if next == current { return Ok(false); }
                self.edit(|e| e.int(image.key, "render_slot", next))?;
                Ok(slot.is_none())
            }
            _ => Err(ShimError::value("unknown render slot operation")),
        }
    }
}
