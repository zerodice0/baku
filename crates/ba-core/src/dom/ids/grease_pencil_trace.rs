use super::*;
use crate::dom::render::grease_pencil::material;
use crate::grease_pencil_potrace::Potrace;
use glam::Vec2;

impl NativeEngine {
    pub fn gp_trace_image(
        &mut self,
        source: Handle,
        selected_target: Option<Handle>,
        options: &serde_json::Map<String, Json>,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        let image_empty = self.value(source)?;
        let ima = image_empty
            .follow("data")
            .filter(|v| v.ty() == "Image")
            .ok_or_else(|| ShimError::invalid("Grease Pencil trace needs an image empty"))?;
        let source_name = image_empty.id_name().to_owned();
        let selected_target=selected_target.filter(|&ob| {
            if self.value(ob).is_ok_and(|v|v.int("type")==30) {return true;}
            warnings.push(format!("Object '{source_name}': selected Grease Pencil trace target is not a Grease Pencil object"));
            false
        });
        let policy = match options
            .get("turnpolicy")
            .and_then(Json::as_str)
            .unwrap_or("MINORITY")
        {
            "FOREGROUND" => 0,
            "BACKGROUND" => 1,
            "LEFT" => 2,
            "RIGHT" => 3,
            "MINORITY" => 4,
            "MAJORITY" => 5,
            "RANDOM" => 6,
            _ => return Err(ShimError::value("invalid Grease Pencil trace turn policy")),
        };
        let tracer = Potrace::load().ok_or_else(|| {
            ShimError::unsupported(format!(
                "Object '{source_name}': Grease Pencil trace requires the Potrace shared library"
            ))
        })?;
        let mode = options
            .get("mode")
            .and_then(Json::as_str)
            .unwrap_or("SINGLE");
        if !matches!(mode, "SINGLE" | "SEQUENCE") {
            return Err(ShimError::value("invalid Grease Pencil trace mode"));
        }
        let kind = ima.int("source");
        let scale = image_empty.float("empty_drawsize");
        let offset = Vec2::from_array(image_empty.floats("ima_ofs"));
        let frames = image_empty
            .follow("iuser")
            .map_or(0, |v| v.int("frames"))
            .clamp(0, 9999) as i32;
        let frame = self.frame();
        let init = if options
            .get("use_current_frame")
            .and_then(Json::as_bool)
            .unwrap_or(true)
        {
            frame.max(0)
        } else {
            0
        };
        let explicit = options
            .get("frame_number")
            .and_then(Json::as_i64)
            .unwrap_or(0)
            .clamp(0, 9999) as i32;
        let sequence = kind == 2 && mode == "SEQUENCE";
        let start = if sequence || explicit == 0 || explicit > frames {
            init
        } else {
            explicit
        };
        let end = if sequence { frames } else { start };
        if end < start || end - start >= 1024 {
            return Err(ShimError::range("invalid Grease Pencil trace frame range"));
        }
        let mut drawings = Vec::new();
        let threshold = options
            .get("threshold")
            .and_then(Json::as_f64)
            .unwrap_or(0.5)
            .clamp(0., 1.) as f32;
        let mut total = 0usize;
        let mut pixels = 0u64;
        for f in start..=end {
            let image = material::read_image(ima, &self.doc.path, f).map_err(|err| {
                ShimError::invalid(format!(
                    "Object '{source_name}': Grease Pencil trace: {err}"
                ))
            })?;
            pixels += u64::from(image.width) * u64::from(image.height);
            if pixels > (64 << 20) {
                return Err(ShimError::range(format!(
                    "Object '{source_name}': Grease Pencil trace pixel budget"
                )));
            }
            let step = scale / image.width.max(image.height) as f32;
            let base = (offset * Vec2::new(image.width as f32, image.height as f32)
                + Vec2::splat(0.5))
                * step;
            let paths = tracer
                .paths(
                    [image.width, image.height],
                    &image.rgba,
                    threshold,
                    policy,
                    |x, y| (base + Vec2::new(x, y) * step).extend(0.).to_array(),
                    gp::MAX_POINTS - total,
                )
                .map_err(|err| {
                    ShimError::invalid(format!(
                        "Object '{source_name}': Grease Pencil trace: {err}"
                    ))
                })?;
            total += paths.position.len();
            drawings.push((if sequence { f } else { frame }, paths));
        }
        let loc = image_empty.floats::<3>("loc");
        let rot = image_empty.floats::<3>("rot");
        let scl = image_empty.floats::<3>("scale");
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                let (ob, data) = if let Some(target) = selected_target {
                    (
                        target,
                        e.ptr(target, "data")?
                            .ok_or_else(|| ShimError::missing("trace target data"))?,
                    )
                } else {
                    let data = e.create(Kind::GreasePencil, "Trace")?;
                    let ob = e.create_object("Trace", Some(data))?;
                    for (name, v) in [("location", loc), ("rotation_euler", rot), ("scale", scl)] {
                        e.set_json(ob, name, json!(v))?;
                    }
                    (ob, data)
                };
                let layer = if let Some(l) = e.gp_active_node(data, false)? {
                    l
                } else {
                    e.gp_add_node(data, "Trace", false, None, true)?
                };
                let materials = e.gp_materials(data)?;
                let slot = if let Some(i) = materials.iter().position(|m| {
                    m.is_some_and(|m| e.value(m).is_ok_and(|v| v.id_name() == "Material"))
                }) {
                    i
                } else {
                    let m = e.create(Kind::Material, "Material")?;
                    e.gp_material_init(m)?;
                    let style = e
                        .gp_ptr_get(m, "grease_pencil")?
                        .ok_or_else(|| ShimError::missing("trace material style"))?;
                    e.gp_set(style, "color", &json!([0., 0., 0., 1.]))?;
                    e.gp_set(style, "fill_color", &json!([0., 0., 0., 1.]))?;
                    e.gp_set(style, "show_fill", &json!(true))?;
                    e.gp_edit_material(data, "append", Some(m), 0)?;
                    materials.len()
                };
                e.gp_object_material_slot(ob, slot)?;
                for (f, p) in drawings {
                    if gp::frames(e.value(layer)?).any(|k| k.number == f) {
                        e.gp_edit_frame(layer, "remove", f, 0, false)?;
                    }
                    e.gp_edit_frame(layer, "new", f, 0, false)?;
                    let d = e
                        .gp_frame_drawing(layer, f)?
                        .ok_or_else(|| ShimError::missing("trace drawing"))?;
                    let n = p.offsets.len() - 1;
                    let attrs = json!({
                        "position":["FLOAT_VECTOR","POINT",p.position],
                        "curve_type":["INT8","CURVE",vec![2;n]],
                        "handle_left":["FLOAT_VECTOR","POINT",p.left],
                        "handle_right":["FLOAT_VECTOR","POINT",p.right],
                        "handle_type_left":["INT8","POINT",p.left_type],
                        "handle_type_right":["INT8","POINT",p.right_type],
                        "fill_id":["INT","CURVE",vec![1;n]],
                        "cyclic":["BOOLEAN","CURVE",vec![true;n]],
                        "hide_stroke":["BOOLEAN","CURVE",vec![true;n]],
                        "material_index":["INT","CURVE",vec![slot;n]]
                    });
                    e.gp_define_drawing(d, &p.offsets, attrs.as_object().unwrap(), 1.)?;
                }
                Ok(())
            })
        })?;
        Ok(())
    }
}
