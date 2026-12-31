//! Owned references for `D` / `C` host bindings. Unlike the old FFI values,
//! these can be kept across calls; records are checked against the document
//! each time the caller dereferences them.
use super::{Handle, Kind, NativeEngine, Result, ShimError};
use glam::{Mat4, Vec4};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RnaRef {
    Data,
    Context,
    Record(Handle),
    Ids(Kind),
    Children(Handle, String),
    Selected,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RnaValue {
    Ref(RnaRef),
    Value(Value),
}

impl RnaRef {
    pub fn root(index: i32) -> Result<Self> {
        match index {
            0 => Ok(Self::Data),
            1 => Ok(Self::Context),
            _ => Err(ShimError::invalid("expected data or context")),
        }
    }
    fn id_rows(engine: &NativeEngine, kind: Kind) -> impl Iterator<Item = (Handle, ba_blend::Value<'_>)> {
        let lifetimes = &engine.doc.lifetimes;
        engine.document().ids(kind.code()).filter_map(move |value| {
            let key = super::Key::id(value.old());
            let generation = lifetimes.known_id(key.old)?;
            Some((Handle { key, generation, row: None }, value))
        })
    }

    /// Visit an ID collection in RNA order with its already resolved record.
    pub fn map_ids<'a, T, F>(
        engine: &'a NativeEngine, kind: Kind, mut map: F,
    ) -> impl Iterator<Item = T> + use<'a, T, F>
    where F: FnMut(Handle, ba_blend::Value<'a>) -> T,
    {
        let mut ids = Vec::with_capacity(engine.document().id_count(kind.code()));
        let mut library_offset = None;
        ids.extend(engine.document().ids(kind.code()).map(|value| {
            let sdna = value.sdna();
            let offset = match library_offset {
                Some((cached, offset)) if cached == sdna => offset,
                _ => {
                    let offset = value.path_offset("id.lib").filter(|&(_, pointer)| pointer).map(|(pos, _)| pos);
                    library_offset = Some((sdna, offset));
                    offset
                }
            };
            let local_name = (offset.map_or_else(|| value.ptr("id.lib"), |pos| value.ptr_at(pos)) == 0).then(|| {
                let name = value.id_name().as_bytes();
                // Compare the usual short ID names without folding every
                // byte again on every comparison of the stable sort.
                let mut prefix = [0; 8];
                for (dst, src) in prefix.iter_mut().zip(name) {
                    *dst = src.to_ascii_lowercase();
                }
                (u64::from_be_bytes(prefix), name.get(prefix.len()..).unwrap_or_default())
            });
            (local_name, value)
        }));
        // Linked IDs compare equal so the stable sort preserves file order.
        type Row<'a> = (Option<(u64, &'a [u8])>, ba_blend::Value<'a>);
        let order = |(a, _): &Row<'a>, (b, _): &Row<'a>| match (a, b) {
            (Some((a, rest_a)), Some((b, rest_b))) => a.cmp(b).then_with(|| {
                rest_a.iter().map(u8::to_ascii_lowercase).cmp(rest_b.iter().map(u8::to_ascii_lowercase))
            }),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
        if !ids.is_sorted_by(|a, b| order(a, b).is_le()) {
            ids.sort_by(order);
        }
        ids.into_iter().filter_map(move |(_, value)| {
            let key = super::Key::id(value.old());
            let generation = engine.doc.lifetimes.known_id(key.old)?;
            Some(map(Handle { key, generation, row: None }, value))
        })
    }

    pub fn len(&self, engine: &NativeEngine) -> Result<usize> {
        match self {
            Self::Ids(kind) => Ok(engine.document().id_count(kind.code())),
            _ => Ok(self.items(engine)?.len()),
        }
    }

    pub fn items(&self, engine: &NativeEngine) -> Result<Vec<Handle>> {
        match self {
            Self::Ids(kind) => Ok(Self::map_ids(engine, *kind, |handle, _| handle).collect()),
            Self::Children(h, key) => engine.collection_items(*h, key),
            Self::Selected => engine.selected_objects(),
            _ => Err(ShimError::invalid("not an RNA collection")),
        }
    }
    pub fn at(&self, engine: &NativeEngine, index: usize) -> Result<Handle> {
        self.items(engine)?
            .get(index)
            .copied()
            .ok_or_else(|| ShimError::range("collection index out of bounds"))
    }
    pub fn named(&self, engine: &NativeEngine, name: &str) -> Result<Option<Handle>> {
        if let Self::Ids(kind) = self {
            return Ok(engine.document().find_rna_id(kind.code(), name)
                .and_then(|id| engine.handle(super::Key::id(id.old())).ok()));
        }
        let sockets = match self {
            Self::Children(node, key) if matches!(key.as_str(), "inputs" | "outputs") => {
                let value = engine.value(*node)?;
                (value.ty() == "bNode").then(|| !matches!(
                    value.string("idname"), "ShaderNodeMix" | "ShaderNodeMapRange"
                ))
            }
            _ => None,
        };
        let mut fallback = None;
        for h in self.items(engine)? {
            let v = engine.value(h)?;
            if let Some(by_identifier) = sockets {
                if v.int("flag") & super::nested::geometry::SOCK_UNAVAILABLE != 0 {
                    continue;
                }
                if by_identifier && v.string("identifier") == name {
                    return Ok(Some(h));
                }
                if fallback.is_none() && v.string("name") == name {
                    fallback = Some(h);
                }
                continue;
            }
            let is_id = v.field("id.name").is_some();
            let label = if v.ty() == "LayerCollection" { v.follow("collection").map(|c| c.id_name()).unwrap_or("") } else if is_id { v.id_name() } else if super::vse::record_type(v)=="Strip" { super::vse::name(v) } else if (v.ty().starts_with("LineStyle") || v.field("modifier.persistent_uid").is_some()) && v.field("modifier.name").is_some() { v.string("modifier.name") } else { v.string("name") };
            if label == name {
                if !is_id || v.ptr("id.lib") == 0 {
                    return Ok(Some(h));
                }
                if fallback.is_none() {
                    fallback = Some(h);
                }
            }
        }
        Ok(fallback)
    }
    pub fn get(&self, engine: &NativeEngine, key: &str) -> Result<RnaValue> {
        use RnaValue::{Ref, Value as Json};
        let ptr = |h: Option<Handle>| h.map_or(Json(Value::Null), |h| Ref(Self::Record(h)));
        match self {
            Self::Data if key == "filepath" => Ok(Json(engine.file_path().into())),
            Self::Data => {
                let kind = match key {
                    "scenes" => Kind::Scene,
                    "objects" => Kind::Object,
                    "meshes" => Kind::Mesh,
                    "materials" => Kind::Material,
                    "linestyles" => Kind::LineStyle,
                    "node_groups" => Kind::ShaderNodeTree,
                    "cameras" => Kind::Camera,
                    "lights" => Kind::Light,
                    "collections" => Kind::Collection,
                    "armatures" => Kind::Armature,
                    "actions" => Kind::Action,
                    "images" => Kind::Image,
                    "worlds" => Kind::World,
                    "texts" => Kind::Text,
                    "fonts" => Kind::Font,
                    "sounds" => Kind::Sound,
                    "movieclips" => Kind::MovieClip,
                    "masks" => Kind::Mask,
                    "volumes" => Kind::Volume,
                    "curves" => Kind::Curve,
                    "hair_curves" => Kind::Curves,
                    "grease_pencils" => Kind::GreasePencil,
                    "shape_keys" => Kind::ShapeKey,
                    "particles" => Kind::ParticleSettings,
                    "textures" => Kind::Texture,
                    "libraries" => Kind::Library,
                    "cache_files" => Kind::CacheFile,
                    _ => super::ids::apidata::kind_for_collection(key).ok_or_else(|| ShimError::missing(key))?,
                };
                Ok(Ref(Self::Ids(kind)))
            }
            Self::Context => match key {
                "scene" | "sequencer_scene" => Ok(ptr(Some(engine.active_scene()?))),
                "view_layer" => Ok(ptr(Some(engine.view_layer()?))),
                "tool_settings" => Ok(ptr(engine.ptr(engine.active_scene()?, "tool_settings")?)),
                "object" | "active_object" => Ok(ptr(engine.active_object())),
                "selected_objects" => Ok(Ref(Self::Selected)),
                "collection" => Ok(ptr(engine.ptr(engine.active_scene()?, "master_collection")?)),
                "layer_collection" => Ok(ptr(
                    engine.ptr(engine.view_layer()?, "active_layer_collection")?,
                )),
                _ => Err(ShimError::missing(key)),
            },
            Self::Record(h) => {
                let record = engine.value(*h)?;
                if matches!((record.ty(), key), ("Object" | "World", "lightgroup")) {
                    return Ok(Json(engine.get_json(*h, key)?));
                }
                // These collection properties are not SDNA pointers; defer
                // reading their members until iteration, indexing or length.
                if matches!((record.ty(), key),
                    ("Scene" | "ViewLayer" | "Collection" | "Group", "objects")
                    | ("Collection" | "Group", "all_objects")
                    | ("bNodeTree", "interface.root_panel.interface_items")
                    | ("bNodeTreeInterfacePanel", "interface_items")
                    | ("CurveProfile", "points")
                    | ("bArmature", "bones" | "edit_bones")
                    | ("bPose", "bones")
                    | ("Bone", "children")
                    | ("MovieClip", "tracking.objects" | "tracking.tracks" | "tracking.plane_tracks" |
                        "tracking.reconstruction.cameras" | "tracking.stabilization.tracks" |
                        "tracking.stabilization.rotation_tracks")
                    | ("MovieTrackingObject", "tracks" | "plane_tracks" | "reconstruction.cameras")
                    | ("MovieTrackingTrack" | "MovieTrackingPlaneTrack", "markers")
                    | ("bScreen", "areas")
                    | ("ScrArea", "spaces" | "regions")
                    | ("SpaceNode", "path")
                    | ("View3D", "region_quadviews")
                    | ("SpaceConsole", "history" | "scrollback"))
                {
                    return Ok(Ref(Self::Children(*h, key.to_owned())));
                }
                if let Ok(value) = engine.ptr(*h, key) {
                    return Ok(ptr(value));
                }
                if engine.collection_items(*h, key).is_ok() {
                    return Ok(Ref(Self::Children(*h, key.to_owned())));
                }
                Ok(Json(engine.get_json(*h, key)?))
            }
            Self::Children(owner, name) if name == "render.views" && key == "active_index" =>
                Ok(Json(engine.get_json(*owner, "render.views.active_index")?)),
            Self::Children(owner, name) if name == "spaces" && key == "active" =>
                Ok(ptr(engine.ptr(*owner, "spaces.active")?)),
            _ => Err(ShimError::invalid("expected an RNA record")),
        }
    }
    pub fn set(&self, engine: &mut NativeEngine, key: &str, value: RnaValue) -> Result<()> {
        if let Self::Children(owner, name) = self
            && name == "render.views" && key == "active_index"
        {
            let RnaValue::Value(value) = value else { return Err(ShimError::value("expected an index")); };
            return engine.set_json(*owner, "render.views.active_index", value);
        }
        let Self::Record(owner) = self else {
            return Err(ShimError::read_only(key));
        };
        if engine.generated_rna_read_only(*owner, key) {
            return Err(ShimError::read_only(key));
        }
        match value {
            RnaValue::Ref(Self::Record(target)) => engine.set_ptr(*owner, key, Some(target)),
            RnaValue::Ref(_) => Err(ShimError::value("expected a record pointer")),
            RnaValue::Value(Value::Null) if engine.ptr(*owner, key).is_ok() => {
                engine.set_ptr(*owner, key, None)
            }
            RnaValue::Value(v) => {
                if engine.generated_rna_read_only(*owner, key) {
                    return Err(ShimError::read_only(key));
                }
                engine.set_json(*owner, key, v)
            }
        }
    }
    pub fn link(&self, engine: &mut NativeEngine, child: Handle) -> Result<()> {
        match self {
            Self::Children(parent, key) if key == "objects" => engine.link_object(*parent, child),
            Self::Children(parent, key) if key == "children" => engine.link_child(*parent, child),
            Self::Children(parent, key) if key == "materials" => {
                engine.append_material(*parent, child)
            }
            _ => Err(ShimError::invalid("expected a linkable collection")),
        }
    }
    pub fn unlink(&self, engine: &mut NativeEngine, child: Handle) -> Result<()> {
        match self {
            Self::Children(parent, key) if key == "objects" => engine.unlink_object(*parent, child),
            Self::Children(parent, key) if key == "children" => engine.unlink_child(*parent, child),
            _ => Err(ShimError::invalid("expected a linkable collection")),
        }
    }
}

impl NativeEngine {
    /// Motion paths store camera-space samples in NDC, retaining depth.
    pub fn motion_path_camera_matrix(&self, scene: Handle) -> Result<Option<Mat4>> {
        let Some(camera) = self.ptr(scene, "camera")? else { return Ok(None); };
        let raw = self.value(scene)?;
        let size = [raw.int("r.xsch").max(1) as u32, raw.int("r.ysch").max(1) as u32];
        let aspect = [raw.float("r.xasp"), raw.float("r.yasp")];
        let projection = self.camera_projection(camera, size, aspect)?;
        let world = Mat4::from_cols_array(&self.world_matrix_columns(camera)?);
        Ok(Some(projection * world.inverse()))
    }

    /// Blender's column-major, OpenGL clip-space camera projection. `size`
    /// is the requested output resolution; pixel aspect is independent.
    pub fn camera_projection(
        &self,
        object: Handle,
        size: [u32; 2],
        aspect: [f32; 2],
    ) -> Result<Mat4> {
        if self.kind(object)? != Kind::Object {
            return Err(ShimError::value("expected a camera object"));
        }
        if size.contains(&0) || !aspect.iter().all(|v| v.is_finite() && *v > 0.) {
            return Err(ShimError::range("invalid camera viewport"));
        }
        let doc = self.doc.evaluation()?;
        let id = doc
            .evaluated()
            .object_id_by_old(object.old())
            .ok_or_else(|| ShimError::missing("camera outside scene"))?;
        let c = doc.graph
            .camera(id)
            .ok_or_else(|| ShimError::missing("object has no evaluated camera"))?;
        let ratio = (size[0] as f32 * aspect[0]) / (size[1] as f32 * aspect[1]);
        let horizontal = c.fit == 1 || (c.fit == 0 && ratio >= 1.);
        let near = c.near;
        let far = c.far;
        let span = match c.projection {
            1 => {
                near * (if c.fit == 2 {
                    c.sensor_y_mm
                } else {
                    c.sensor_x_mm
                }) / c.lens_mm
            }
            2 => c.ortho_scale,
            _ => return Err(ShimError::unsupported("nonlinear projection")),
        };
        let (width, height) = if horizontal {
            (span, span / ratio)
        } else {
            (span * ratio, span)
        };
        let x = 2. * c.shift_x * span / width;
        let y = 2. * c.shift_y * span / height;
        let depth = far - near;
        let projection = if c.projection == 1 {
            Mat4::from_cols(
                Vec4::X * (2. * near / width),
                Vec4::Y * (2. * near / height),
                Vec4::new(x, y, -(far + near) / depth, -1.),
                Vec4::new(0., 0., -2. * far * near / depth, 0.),
            )
        } else {
            Mat4::from_cols(
                Vec4::X * (2. / width),
                Vec4::Y * (2. / height),
                Vec4::Z * (-2. / depth),
                Vec4::new(-x, -y, -(far + near) / depth, 1.),
            )
        };
        if !projection.is_finite() {
            return Err(ShimError::value("invalid camera optics"));
        }
        Ok(projection)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::ResetSpec;
    #[test]
    fn roots_resolve_and_camera_projects_center() -> Result<()> {
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?;
        let engine = NativeEngine::from_bytes(&bytes)?;
        let RnaValue::Ref(objects) = RnaRef::root(0)?.get(&engine, "objects")? else {
            unreachable!()
        };
        let camera = objects.named(&engine, "Camera")?.unwrap();
        let p = engine.camera_projection(camera, [1920, 1080], [1., 1.])?;
        let projected = p * Vec4::new(0., 0., -2., 1.);
        assert_eq!([projected.x, projected.y], [0., 0.]);
        assert!((projected.z / projected.w).abs() < 1.);
        assert_eq!(
            RnaRef::Context.get(&engine, "scene")?,
            RnaValue::Ref(RnaRef::Record(engine.active_scene()?))
        );
        Ok(())
    }
}
