use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, Value, delete_graph, paint_canvas};
use crate::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, ids::view_layers::unique_name};
use std::collections::HashSet;

const VERTEX: i64 = 1;
const IMAGE: i64 = 2;
const PAINT: i64 = 0;
const WEIGHT: i64 = 2;
const ANTIALIAS: i64 = 1 << 1;

pub(super) const TYPES: [&str; 4] = ["PAINT", "DISPLACE", "WEIGHT", "WAVE"];

pub(super) fn output_names(canvas: Option<Value<'_>>, except: u64, ty: i64, format: i64) -> [String; 2] {
    let names = canvas.into_iter().flat_map(|c| c.list("surfaces"))
        .filter(|s| s.old() != except && s.int("type") == ty && s.int("format") == format)
        .flat_map(|s| [s.string("output_name"), s.string("output_name2")])
        .collect::<HashSet<_>>();
    let prefix = if format == IMAGE { "" } else { "dp_" };
    let fields = match ty {
        1 => ["displace", "displace"],
        WEIGHT => ["weight", "weight"],
        3 => ["wave", "wave"],
        _ => ["paintmap", "wetmap"],
    };
    if fields[0] == fields[1] {
        [unique_name(&names, &format!("{prefix}{}", fields[0])).into_owned(), format!("{prefix}{}", fields[1])]
    } else {
        fields.map(|field| unique_name(&names, &format!("{prefix}{field}")).into_owned())
    }
}

fn delete_surface(e: &mut Edit<'_>, owner: Value<'_>, surface: Value<'_>) -> Result<()> {
    delete_graph(e, owner, [surface.ptr("ptcaches.first"), surface.ptr("effector_weights"), surface.ptr("data")])?;
    e.delete(Key::data(owner.old(), surface.old()))
}

pub(super) fn delete_canvas(e: &mut Edit<'_>, owner: Value<'_>, address: u64) -> Result<()> {
    if let Some(canvas) = owner.get(address) {
        for surface in canvas.list("surfaces") { delete_surface(e, owner, surface)?; }
        e.delete(Key::data(owner.old(), address))?;
    }
    Ok(())
}

impl NativeEngine {
    pub fn dynamic_paint_canvas(&self, object: Handle) -> Result<Option<Handle>> {
        for modifier in self.modifiers(object)? {
            if self.value(modifier)?.ty() == "DynamicPaintModifierData" {
                return self.ptr(modifier, "canvas_settings");
            }
        }
        Ok(None)
    }

    pub fn dynamic_paint_active_surface(&self, canvas: Handle) -> Result<Option<Handle>> {
        let data = self.value(canvas)?;
        let Ok(index) = usize::try_from(data.int("active_sur")) else { return Ok(None); };
        data.list("surfaces").nth(index)
            .map(|surface| self.handle(Key::data(canvas.owner(), surface.old()))).transpose()
    }

    pub fn dynamic_paint_surface_slot(&mut self, object: Handle, add: bool) -> Result<bool> {
        let Some(canvas) = self.dynamic_paint_canvas(object)? else { return Ok(false); };
        let record = self.value(canvas)?;
        if add {
            let index = record.list("surfaces").count() as i64;
            let scene = self.value(self.active_scene()?)?;
            let range = [scene.int("r.sfra"), scene.int("r.efra")];
            let path = self.physics_cache_path("cache_dynamicpaint")?;
            self.edit(|e| {
                paint_canvas(e, canvas.key, range, &path)?;
                e.int(canvas.key, "active_sur", index)
            })?;
        } else if let Some(surface) = self.dynamic_paint_active_surface(canvas)? {
            let index = record.int("active_sur");
            self.edit(|e| {
                let owner = e.value(object.key)?;
                let data = e.value(surface.key)?;
                e.unlink(canvas.key, "surfaces", surface.key)?;
                delete_surface(e, owner, data)?;
                e.int(canvas.key, "active_sur", index - 1)
            })?;
        }
        Ok(true)
    }

    pub(in crate::dom) fn set_dynamic_paint_canvas(&mut self, h: Handle, path: &str, value: &serde_json::Value) -> Result<bool> {
        if path != "canvas_surfaces.active_index" { return Ok(false); }
        let max = self.value(h)?.list("surfaces").count().saturating_sub(1) as i64;
        let index = value.as_i64().ok_or_else(|| ShimError::value("active_index expects an integer"))?.clamp(0, max);
        self.edit(|e| e.int(h.key, "active_sur", index))?;
        Ok(true)
    }

    pub(in crate::dom) fn set_dynamic_paint_surface(&mut self, h: Handle, path: &str, value: &serde_json::Value) -> Result<bool> {
        if !matches!(path, "surface_type" | "surface_format" | "name") { return Ok(false); }
        let record = self.value(h)?;
        let canvas = record.follow("canvas");
        let name = value.as_str().ok_or_else(|| ShimError::value("expected a string"))?;
        if path == "name" {
            let used = canvas.into_iter().flat_map(|v| v.list("surfaces"))
                .filter(|s| s.old() != h.old()).map(|s| s.string("name")).collect();
            let name = &name[..name.floor_char_boundary(name.len().min(63))];
            let name = unique_name(&used, if name.is_empty() { "Surface" } else { name }).into_owned();
            self.edit(|e| e.string(h.key, "name", &name))?;
            return Ok(true);
        }
        let mut ty = record.int("type");
        let mut format = record.int("format");
        if path == "surface_type" {
            ty = TYPES.iter().position(|&item| item == name).filter(|&ty| match ty {
                1 => matches!(format, VERTEX | IMAGE),
                2 => format == VERTEX,
                _ => true,
            }).ok_or_else(|| ShimError::value(format!("invalid surface type {name:?}")))? as i64;
        } else {
            format = match name {
                "VERTEX" => VERTEX,
                "IMAGE" => IMAGE,
                _ => return Err(ShimError::value("surface_format expects VERTEX or IMAGE")),
            };
            if format == IMAGE && ty == WEIGHT { ty = PAINT; }
        }
        let outputs = output_names(canvas, h.old(), ty, format);
        let flags = (record.int("flags") & !ANTIALIAS) | if format == IMAGE { ANTIALIAS } else { 0 };
        let cache = record.ptr("pointcache");
        let runtime = record.ptr("data");
        self.edit(|e| {
            if runtime != 0 {
                delete_graph(e, e.value(Key::id(h.owner()))?, [runtime])?;
                e.ptr(h.key, "data", 0)?;
            }
            if cache != 0 {
                let key = Key::data(h.owner(), cache);
                let data = e.value(key)?;
                e.int(key, "flag", (data.int("flag") & !(1 << 2)) | (1 << 1))?;
                e.int(key, "simframe", 0)?;
            }
            e.int(h.key, "type", ty)?;
            e.int(h.key, "format", format)?;
            e.int(h.key, "flags", flags)?;
            e.floats(h.key, "depth_clamp", &[if format == IMAGE { 1. } else { 0. }])?;
            e.string(h.key, "output_name", &outputs[0])?;
            e.string(h.key, "output_name2", &outputs[1])
        })?;
        Ok(true)
    }

    pub fn dynamic_paint_output_toggle(&mut self, object: Handle, output: usize) -> Result<bool> {
        let Some(canvas) = self.dynamic_paint_canvas(object)? else { return Ok(false); };
        let Some(surface) = self.dynamic_paint_active_surface(canvas)? else { return Ok(false); };
        let data = self.value(surface)?;
        if data.int("format") != VERTEX { return Ok(true); }
        let field = if output == 0 { "output_name" } else { "output_name2" };
        let name = data.string(field).to_owned();
        match data.int("type") {
            WEIGHT => {
                if self.mesh_vertex_group_names(object)?.contains(&name) {
                    self.vertex_groups_remove(object, &[name], false)?;
                } else {
                    self.vertex_group_new(object, &name)?;
                }
            }
            PAINT => {
                let Some(mesh) = self.ptr(object, "data")? else { return Ok(false); };
                let attrs = self.mesh_attributes(mesh)?;
                let corner_byte = |attr: &&crate::dom::MeshAttributeInfo| attr.domain == "CORNER" && attr.data_type == "BYTE_COLOR";
                if attrs.iter().filter(corner_byte).any(|attr| attr.name == name) {
                    self.mesh_attribute_remove(mesh, &name)?;
                } else {
                    let names = attrs.iter().map(|attr| attr.name.as_str()).collect();
                    let name = unique_name(&names, if name.is_empty() { "Attribute" } else { &name });
                    let current = self.value(mesh)?.string("active_color_attribute");
                    let values = if attrs.iter().filter(corner_byte).any(|attr| attr.name == current) {
                        self.foreach_get_floats(mesh, "color_attributes", current, 4)?
                    } else {
                        let count = self.mesh_attribute_domain_count(mesh, MeshAttributeDomain::Corner)?;
                        let mut values = vec![0.; count * 4];
                        for rgba in values.chunks_exact_mut(4) { rgba[3] = 1.; }
                        values
                    };
                    self.mesh_attribute_set(mesh, &name, MeshAttributeDomain::Corner, MeshAttributeType::ByteColor, MeshAttributeValues::Floats(&values))?;
                    self.edit(|e| {
                        let data = e.value(mesh.key)?;
                        let old = data.ptr("active_color_attribute");
                        if data.string("active_color_attribute") != name {
                            let mut bytes = name.as_bytes().to_vec();
                            bytes.push(0);
                            let new = e.raw(mesh.old(), &bytes)?;
                            e.ptr(mesh.key, "active_color_attribute", new.old)?;
                            if old != 0 && old != data.ptr("default_color_attribute") && data.has_local_block(old) {
                                e.delete(Key::data(mesh.old(), old))?;
                            }
                        }
                        Ok(())
                    })?;
                }
            }
            _ => {}
        }
        Ok(true)
    }
}
