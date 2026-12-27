use super::*;
use glam::{EulerRot, Mat4, Quat, Vec3};

pub(super) use ba_core::blend_bridge::FieldValue as Value;

pub(super) fn socket_default(socket: Record<'_>) -> Option<Value> {
    let value = socket.follow("default_value");
    match socket.int("type") {
        7 => Some(Value::Text(value.map_or("", |s| s.string("value")).into())),
        8 => Some(Value::Object(value.map_or(0, |s| s.ptr("value")))),
        14 => {
            let [x, y, z] = value.map_or([0.; 3], |s| s.floats("value_euler"));
            Some(Value::Rotation(Quat::from_euler(EulerRot::XYZEx, x, y, z)))
        }
        16 => Some(Value::Matrix(Mat4::IDENTITY)),
        19 => Some(Value::Font(value.map_or(0, |s| s.ptr("value")))),
        _ => None,
    }
}

impl<'a> Compiler<'a> {
    pub(super) fn context_value(&mut self, scope: usize, node: Record<'a>, input: &str) -> Result<Option<Value>, CommandError> {
        let Some(socket) = node.list("inputs").find(|s| s.string("identifier") == input) else { return Ok(None); };
        if let Some((step, _)) = self.source(scope, socket)? {
            if let Step::Context(value) = &self.steps[step] { return Ok(Some(value.clone())); }
        }
        Ok(socket_default(socket))
    }

    pub(super) fn constant_input(&self, index: usize, memo: &mut HashMap<usize, Option<Pixel>>) -> Option<Pixel> {
        if let Some(value) = memo.get(&index) { return *value; }
        let value = (|| match &self.steps[index] {
            Step::Constant(value) => Some(*value),
            Step::Cast(input, from, to) => Some(from.convert(*to, self.constant_input(*input, memo)?)),
            Step::Node { kind, args, .. } => {
                let data = args.iter().map(|&index| self.constant_input(index, memo).map(Data::Constant))
                    .collect::<Option<Vec<_>>>()?;
                let shape = Shape { w: 1, h: 1 };
                match kind {
                    Kernel::Point(op) => op.apply_owned(data),
                    Kernel::Fields(op) => op.apply(&data, shape),
                    Kernel::Spatial(op) => op.apply(&data, shape),
                    _ => return None,
                }.ok()?.constant("input").ok()
            }
            _ => None,
        })();
        memo.insert(index, value);
        value
    }

    fn formatted_text(&mut self, scope: usize, node: Record<'a>) -> Result<Step, CommandError> {
        use ba_core::format_string::{Item, format};
        let Some(Value::Text(template)) = self.context_value(scope, node, "Format")? else {
            return Ok(Step::Context(Value::Text(String::new())));
        };
        let mut items = Vec::new();
        let mut constants = HashMap::new();
        for socket in node.list("inputs").filter(|s| s.string("identifier").starts_with("Item_")) {
            let ty = ValueType::from_socket(socket);
            let index = self.input(scope, socket, ty)?;
            let item = match socket.int("type") {
                0 | 6 => {
                    let default = socket.follow("default_value");
                    let value = if self.scopes[scope].incoming.contains_key(&socket.old()) {
                        self.constant_input(index, &mut constants).map(|p| p[0])
                    } else { None };
                    if socket.int("type") == 0 {
                        Item::Float(value.unwrap_or_else(|| default.map_or(0., |s| s.float("value"))))
                    } else {
                        Item::Int(value.map_or_else(|| default.map_or(0, |s| s.int("value") as i32), |f| f as i32))
                    }
                }
                7 => match self.context_value(scope, node, socket.string("identifier"))? {
                    Some(Value::Text(text)) => Item::Text(text),
                    _ => Item::Text(String::new()),
                },
                _ => continue,
            };
            items.push((socket.string("name").to_owned(), item));
        }
        let text = match format(&template, &items) {
            Ok(text) => text,
            Err(message) => {
                self.warnings.push(format!("{}: {message}", label(node)));
                String::new()
            }
        };
        Ok(Step::Context(Value::Text(text)))
    }

    fn context_object(&mut self, scope: usize, node: Record<'a>, input: &str) -> Result<Option<Record<'a>>, CommandError> {
        if let Some(Value::Object(id)) = self.context_value(scope, node, input)? {
            return Ok(self.eng.document().get(id).filter(|o| o.ty() == "Object"));
        }
        Ok(None)
    }

    pub(super) fn contextual_node(
        &mut self, scope: usize, node: Record<'a>, output: Record<'a>,
    ) -> Result<Option<Step>, CommandError> {
        let id = output.string("identifier");
        let scalar_step = |value| Step::Constant(pixels::scalar(value));
        let matrix_step = |matrix| Step::Context(Value::Matrix(matrix));
        let default = || socket_default(output).map_or(Step::Constant([0.; 4]), Step::Context);
        let step = match node.string("idname") {
            "GeometryNodeInputActiveCamera" => Step::Context(Value::Object(self.active_camera().map_or(0, |c| c.old()))),
            "GeometryNodeInputObject" => Step::Context(Value::Object(node.ptr("id"))),
            "GeometryNodeInputFont" => Step::Context(Value::Font(node.ptr("id"))),
            "GeometryNodeImportText" => {
                let Some(Value::Text(path)) = self.context_value(scope, node, "Path")? else {
                    return Ok(Some(default()));
                };
                let text = if path.is_empty() {
                    String::new()
                } else {
                    let path = self.resolve_compositor_asset(node, &path)?;
                    match std::fs::read_to_string(&path) {
                        Ok(text) => text,
                        Err(err) => {
                            self.warnings.push(format!("{}: {err}", label(node)));
                            String::new()
                        }
                    }
                };
                Step::Context(Value::Text(text))
            }
            "CompositorNodeStringToImage" => {
                let Some(Value::Text(text)) = self.context_value(scope, node, "String")? else { return Ok(Some(default())); };
                let Some(Value::Font(id)) = self.context_value(scope, node, "Font")? else { return Ok(Some(default())); };
                let Some(font) = self.eng.document().get(id).filter(|v| v.ty() == "VFont") else {
                    return Ok(Some(default()));
                };
                let mut value = |arg| {
                    let index = self.arg(scope, node, arg)?;
                    Ok::<_, CommandError>(match self.steps[index] { Step::Constant(p) => p[0], _ => 0. })
                };
                let size = value(Arg::float("Size", 128.))?;
                let horizontal = value(Arg::menu("Horizontal Alignment", 1))? as i32;
                let vertical = value(Arg::menu("Vertical Alignment", 2))? as i32;
                let wrap = if value(Arg::boolean("Wrap", true))? != 0. {
                    Some(value(Arg::float("Wrap Width", 1920.))?.max(0.) as i32)
                } else { None };
                let source = font.string("filepath");
                let external;
                let data = if source == "<builtin>" || source.is_empty() { None }
                    else if let Some(bytes) = font.follow("packedfile").and_then(|packed| packed.data("data")) { Some(bytes) }
                    else {
                        let path = self.resolve_compositor_asset(node, source)?;
                        external = std::fs::read(path).map_err(|e| node_error(node, &e.to_string()))?;
                        Some(external.as_slice())
                    };
                Step::Image(super::font::render(&text, data, size, horizontal, vertical, wrap)
                    .map_err(|err| node_error(node, &err))?)
            }
            "GeometryNodeObjectInfo" => {
                let Some(object) = self.context_object(scope, node, "Object")? else { return Ok(Some(default())); };
                let mat = self.world_matrix(object)?;
                match id {
                    "Transform" => matrix_step(mat),
                    "Location" => Step::Constant(mat.w_axis.truncate().extend(0.).to_array()),
                    "Rotation" | "Scale" => {
                        let (scale, rotation, _) = mat.to_scale_rotation_translation();
                        if id == "Rotation" { Step::Context(Value::Rotation(rotation)) }
                        else { Step::Constant(scale.extend(0.).to_array()) }
                    }
                    _ => return Err(node_error(node, "unknown Object Info output")),
                }
            }
            "FunctionNodeFormatString" => return self.formatted_text(scope, node).map(Some),
            "FunctionNodeInputString" => {
                let bytes = node.follow("storage").and_then(|s| s.data("string")).unwrap_or_default();
                let text = bytes.split(|&b| b == 0).next().unwrap_or_default();
                Step::Context(Value::Text(String::from_utf8_lossy(text).into()))
            }
            "FunctionNodeInputIntVector" => {
                let vector = node.follow("storage").and_then(|s| s.field("vector"));
                Step::Constant(std::array::from_fn(|i| if i < 3 {
                    vector.and_then(|v| v.at(i)).map_or(0., |v| v.int("") as f32)
                } else { 0. }))
            }
            "CompositorNodeSequencerStripInfo" => {
                let Some((_, _, strip)) = self.strip else { return Ok(Some(default())); };
                let transform = strip.follow("data").and_then(|data| data.follow("transform"));
                let t = |key, fallback| transform.map_or(fallback, |xf| xf.float(key));
                match id {
                    "Start Frame" | "End Frame" => {
                        let fps = ba_core::dom::vse::fps(self.scene);
                        let bounds = ba_core::dom::vse::bounds(strip, fps);
                        scalar_step(bounds[usize::from(id == "End Frame")] as f32)
                    }
                    "Location" => Step::Constant([t("xofs", 0.), t("yofs", 0.), 0., 0.]),
                    "Rotation" => scalar_step(t("rotation", 0.)),
                    "Scale" => Step::Constant([t("scale_x", 1.), t("scale_y", 1.), 0., 0.]),
                    _ => return Err(node_error(node, "unknown Strip Info output")),
                }
            }
            "GeometryNodeCameraInfo" => {
                let Some(object) = self.context_object(scope, node, "Camera")? else { return Ok(Some(default())); };
                let Some(camera) = object.follow("data").filter(|v| v.ty() == "Camera") else {
                    self.warnings.push(format!("{}: Object is not a camera", label(node)));
                    return Ok(Some(default()));
                };
                let size = [self.scene.int("r.xsch") as u32, self.scene.int("r.ysch") as u32];
                let aspect = [self.scene.float("r.xasp"), self.scene.float("r.yasp")];
                let ratio = (size[0] as f32 * aspect[0]) / (size[1] as f32 * aspect[1]);
                let fit = camera.int("sensor_fit");
                let horizontal = fit == 1 || (fit == 0 && ratio >= 1.);
                let sensor = camera.float(if fit == 2 { "sensor_y" } else { "sensor_x" });
                let shift = [camera.float("shiftx"), camera.float("shifty")];
                match id {
                    "Projection Matrix" => {
                        let handle = self.eng.find(Kind::Object, object.id_name()).map_err(super::super::render_err)?;
                        matrix_step(self.eng.camera_projection(handle, size, aspect).map_err(super::super::render_err)?)
                    }
                    "Focal Length" => scalar_step(camera.float("lens")),
                    "Sensor" => Step::Constant(if horizontal { [sensor, sensor / ratio, 0., 0.] }
                        else { [sensor * ratio, sensor, 0., 0.] }),
                    "Shift" => Step::Constant(if horizontal { [shift[0], shift[1] * ratio, 0., 0.] }
                        else { [shift[0] / ratio, shift[1], 0., 0.] }),
                    "Clip Start" => scalar_step(camera.float("clip_start")),
                    "Clip End" => scalar_step(camera.float("clip_end")),
                    "Focus Distance" => {
                        let mut distance = camera.float("dof.focus_distance");
                        if let Some(target) = camera.follow("dof.focus_object") {
                            let mut target_world = self.world_matrix(target)?;
                            let subtarget = camera.string("dof.focus_subtarget");
                            if !subtarget.is_empty() && let Some(pose) = target.follow("pose")
                                && let Some(channel) = pose.list("chanbase").find(|p| p.string("name") == subtarget)
                            {
                                target_world *= matrix(channel, "pose_mat");
                            }
                            let camera_world = self.world_matrix(object)?;
                            let z = camera_world.z_axis.truncate().normalize_or_zero();
                            distance = z.dot((target_world.w_axis - camera_world.w_axis).truncate()).abs();
                        }
                        scalar_step(distance)
                    }
                    "Is Orthographic" => scalar_step(f32::from(camera.int("type") == 1)),
                    "Orthographic Scale" => scalar_step(camera.float("ortho_scale")),
                    _ => return Err(node_error(node, "unknown Camera Info output")),
                }
            }
            "GeometryNodeBoneInfo" => {
                let Some(object) = self.context_object(scope, node, "Armature")? else { return Ok(Some(default())); };
                let Some(armature) = object.follow("data").filter(|v| v.ty() == "bArmature") else {
                    self.warnings.push(format!("{}: Object is not an armature", label(node)));
                    return Ok(Some(default()));
                };
                let Some(Value::Text(name)) = self.context_value(scope, node, "Bone Name")?.filter(|v| matches!(v, Value::Text(s) if !s.is_empty()))
                    else { return Ok(Some(default())); };
                let handle = self.eng.find(Kind::Object, object.id_name()).map_err(super::super::render_err)?;
                let data = self.eng.find(Kind::Armature, armature.id_name()).map_err(super::super::render_err)?;
                let (Ok(bone), Ok(channel)) = (self.eng.find_bone(data, &name), self.eng.find_pose_bone(handle, &name)) else {
                    if id != "Exists" { self.warnings.push(format!("{}: Bone {name:?} not found", label(node))); }
                    return Ok(Some(default()));
                };
                let bone = self.eng.value(bone).map_err(super::super::render_err)?;
                let channel = self.eng.value(channel).map_err(super::super::render_err)?;
                match id {
                    "Exists" => scalar_step(1.),
                    "Rest Length" => scalar_step(bone.float("length")),
                    "Envelope Distance" => scalar_step(bone.float("dist")),
                    "Radius Head" => scalar_step(bone.float("rad_head")),
                    "Radius Tail" => scalar_step(bone.float("rad_tail")),
                    "Rest Pose" => matrix_step(matrix(bone, "arm_mat")),
                    "Transform Pose" => matrix_step(channel_transform(channel, bone)),
                    "Pose" | "Local Pose" => {
                        let pose = self.eng.evaluated_bone_matrices(handle).map_err(super::super::render_err)?;
                        let value = |name: &str| pose.bones.iter().find(|b| b.name == name).map_or(Mat4::IDENTITY, |b| b.matrix);
                        let evaluated = value(name.as_ref());
                        let result = if id == "Pose" { evaluated } else {
                            let parent = bone.follow("parent");
                            let parent_rest = parent.map_or(Mat4::IDENTITY, |p| matrix(p, "arm_mat"));
                            let parent_pose = parent.map_or(Mat4::IDENTITY, |p| value(p.string("name")));
                            matrix(bone, "arm_mat").inverse() * parent_rest * parent_pose.inverse() * evaluated
                        };
                        matrix_step(result)
                    }
                    _ => return Err(node_error(node, "unknown Bone Info output")),
                }
            }
            "FunctionNodeSeparateMatrix" => {
                let Some(Value::Matrix(m)) = self.context_value(scope, node, "Matrix")? else { return Ok(None); };
                let index = output_index(node, output).ok_or_else(|| node_error(node, "unknown matrix component"))?;
                scalar_step(m.to_cols_array()[index])
            }
            "FunctionNodeSeparateTransform" => {
                let Some(Value::Matrix(m)) = self.context_value(scope, node, "Transform")? else { return Ok(None); };
                let vec = |v: Vec3| Step::Constant(v.extend(0.).to_array());
                match id {
                    "Translation" => vec(m.w_axis.truncate()),
                    "Scale" => vec(Vec3::new(m.x_axis.truncate().length(), m.y_axis.truncate().length(), m.z_axis.truncate().length())),
                    "Rotation" => {
                        let (_, rotation, _) = m.to_scale_rotation_translation();
                        Step::Context(Value::Rotation(rotation))
                    }
                    _ => return Err(node_error(node, "unknown transform component")),
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(step))
    }

    pub(super) fn resolve_compositor_asset(
        &self, node: Record<'_>, source: &str,
    ) -> Result<std::path::PathBuf, CommandError> {
        let path = std::path::PathBuf::from(crate::expand_path(source, &self.eng.file_path())?);
        let path = if let Some(resolve) = self.image_resolve {
            resolve(&path).map_err(|err| node_error(node, &err.to_string()))?
        } else { path };
        super::super::file_scope::approved_input(path).map_err(|err| node_error(node, &err))
    }

    fn active_camera(&self) -> Option<Record<'a>> {
        let frame = self.scene.int("r.cfra");
        self.scene.list("markers").filter(|marker| marker.int("frame") <= frame && marker.ptr("camera") != 0)
            .max_by_key(|marker| marker.int("frame")).and_then(|m| m.follow("camera"))
            .or_else(|| self.scene.follow("camera"))
    }

    fn world_matrix(&self, object: Record<'a>) -> Result<Mat4, CommandError> {
        let handle = self.eng.find(Kind::Object, object.id_name()).map_err(super::super::render_err)?;
        Ok(Mat4::from_cols_array(&self.eng.object_world_matrix(handle).map_err(super::super::render_err)?))
    }
}

fn output_index(node: Record<'_>, socket: Record<'_>) -> Option<usize> {
    node.list("outputs").position(|s| s.old() == socket.old())
}

fn matrix(record: Record<'_>, key: &str) -> Mat4 {
    Mat4::from_cols_array(&record.floats::<16>(key))
}

fn channel_transform(channel: Record<'_>, bone: Record<'_>) -> Mat4 {
    let rot = match channel.int("rotmode") {
        -1 => {
            let axis = Vec3::from_array(channel.floats::<3>("rotAxis")).normalize_or_zero();
            if axis == Vec3::ZERO { Quat::IDENTITY } else { Quat::from_axis_angle(axis, channel.float("rotAngle")) }
        }
        0 => {
            let [w, x, y, z] = channel.floats::<4>("quat");
            let q = Quat::from_xyzw(x, y, z, w);
            if q.length_squared() == 0. { Quat::IDENTITY } else { q.normalize() }
        }
        mode => {
            let [x, y, z] = channel.floats::<3>("eul");
            match mode {
                2 => Quat::from_euler(EulerRot::XZYEx, x, z, y),
                3 => Quat::from_euler(EulerRot::YXZEx, y, x, z),
                4 => Quat::from_euler(EulerRot::YZXEx, y, z, x),
                5 => Quat::from_euler(EulerRot::ZXYEx, z, x, y),
                6 => Quat::from_euler(EulerRot::ZYXEx, z, y, x),
                _ => Quat::from_euler(EulerRot::XYZEx, x, y, z),
            }
        }
    };
    let scale = Vec3::from_array(channel.floats::<3>("scale"));
    let location = if bone.int("flag") & (1 << 4) != 0 { Vec3::ZERO }
        else { Vec3::from_array(channel.floats::<3>("loc")) };
    Mat4::from_scale_rotation_translation(scale, rot, location)
}
