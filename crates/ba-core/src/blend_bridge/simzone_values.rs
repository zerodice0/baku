//! Single color, matrix and bundle socket values used by stateful nodes.
use super::*;

pub(super) type Bundle = Vec<(String, String, Value)>;

fn keep_color(node: &Node) -> bool {
    matches!(
        node.idname.as_str(),
        "GeometryNodeSimulationInput"
            | "GeometryNodeSimulationOutput"
            | "GeometryNodeBake"
            | "NodeCombineBundle"
            | "GeometryNodeStoreNamedAttribute"
            | "GeometryNodeFieldAtIndex"
            | "GeometryNodeFieldOnDomain"
            | "GeometryNodeSampleCurve"
            | "GeometryNodeSwitch"
            | "GeometryNodeIndexSwitch"
            | "GeometryNodeMenuSwitch"
            | "GeometryNodeRepeatInput"
            | "GeometryNodeRepeatOutput"
            | "ShaderNodeMix"
            | "NodeGroupOutput"
            | "GeometryNodeGroup"
    )
}

pub(super) fn color_default(socket: &Socket, raw: Option<ba_blend::Value<'_>>) -> Value {
    let rgba = raw
        .filter(|v| v.ty() == "bNodeSocketValueRGBA")
        .map(|v| v.floats::<4>("value"))
        .or_else(|| {
            if let SocketValue::Color(v) = socket.default {
                Some(v)
            } else {
                None
            }
        })
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    Value::Color(rgba)
}

pub(super) fn socket_color(
    node: &Node,
    socket: &Socket,
    raw: Option<ba_blend::Value<'_>>,
) -> Option<Value> {
    (socket.type_code == 2 && keep_color(node)).then(|| color_default(socket, raw))
}

pub(super) fn link_color(node: &Node, socket: &Socket, value: [f32; 4]) -> Value {
    if socket.type_code == 2 && keep_color(node) {
        Value::Color(value)
    } else {
        literal(Scalar::Vector([value[0], value[1], value[2]]))
    }
}

pub(super) fn color_fields(value: Value) -> Result<(Rc<Field>,Rc<Field>)> {
    Ok(match value {
        Value::Color([r,g,b,a]) => (Rc::new(Field::Const(Scalar::Vector([r,g,b]))),Rc::new(Field::Const(Scalar::Float(a)))),
        Value::Field(f) => match &*f {
            Field::Color(rgb,alpha) => (rgb.clone(),alpha.clone()),
            _ => (convert(f,Kind::Vector),Rc::new(Field::Const(Scalar::Float(1.0)))),
        }
        _ => bail!("expected color fields"),
    })
}

pub(super) fn color_attribute(name: &str) -> Field {
    Field::Color(
        Rc::new(Field::Attribute(
            format!(".ba_col_rgb.{name}"),
            Kind::Vector,
        )),
        Rc::new(Field::Attribute(format!(".ba_col_a.{name}"), Kind::Float)),
    )
}

impl Interp<'_, '_> {
    pub(super) fn store_color(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
        geo: &Rc<Geo>,
    ) -> Result<Value> {
        let raw_domain = self.storage_int(
            &frame.tree.nodes[index],
            "NodeGeometryStoreNamedAttribute",
            "domain",
        )?;
        let domain = match raw_domain {
            4 => Domain::Face,
            5 => Domain::Point,
            _ => attribute_domain(raw_domain)?,
        };
        let proxy;
        let source: &Geo = if raw_domain == 5 {
            let Some(instances) = &geo.instances else {
                return Ok(Value::Geo(Some(geo.clone())));
            };
            proxy = simzone_realize::instance_proxy(instances);
            &proxy
        } else {
            geo
        };
        let name = self.text(frame, index, "Name")?;
        if name.is_empty() {
            return Ok(Value::Geo(Some(geo.clone())));
        }
        ensure!(
            !name.starts_with('.') && name != "position" && name != "custom_normal",
            "unsupported color attribute name"
        );
        let selection = self.field(frame, index, &["Selection"])?;
        let socket = find_input(&frame.tree.nodes[index], &["Value"])?;
        let (rgb, alpha) = color_fields(self.input(frame,index,socket)?)?;
        let mut eval = if raw_domain == 5 {
            FieldEval::new(source, domain, self.remaining)
        } else {
            FieldEval::shared(geo, domain, self.remaining, &mut self.normals)
        };
        let selection = eval.bools(&selection)?;
        let rgb = eval.eval(&rgb)?;
        let alpha = eval.eval(&alpha)?;
        drop(eval);
        if !selection.contains(&true) {
            return Ok(Value::Geo(Some(geo.clone())));
        }
        let mut result = self.copy(geo)?;
        for (prefix, data, kind) in [
            (".ba_col_rgb.", rgb, Kind::Vector),
            (".ba_col_a.", alpha, Kind::Float),
        ] {
            let key = format!("{prefix}{name}");
            let mut values = match source.attr(&key) {
                Some(attr) => source.read_attr(attr, domain)?.0,
                None => Data::zeros(kind, selection.len()),
            };
            match (&mut values, &*data) {
                (Data::Vector(dst), Data::Vector(src)) => dst
                    .iter_mut()
                    .zip(src)
                    .zip(selection.iter())
                    .filter(|(_, keep)| **keep)
                    .for_each(|((d, s), _)| *d = *s),
                (Data::Float(dst), Data::Float(src)) => dst
                    .iter_mut()
                    .zip(src)
                    .zip(selection.iter())
                    .filter(|(_, keep)| **keep)
                    .for_each(|((d, s), _)| *d = *s),
                _ => bail!("invalid color attribute components"),
            }
            if raw_domain == 5 {
                let attrs = &mut result.instances.as_mut().expect("instance component").attrs;
                if let Some(attr) = attrs.iter_mut().find(|attr| attr.name == key) {
                    attr.data = values;
                    attr.storage = Storage::Array;
                } else {
                    attrs.push(mesh_nodes::Attr { name: key, domain, data: values, storage: Storage::Array });
                }
            } else {
                result.set_attr(&key, domain, values, Storage::Array);
            }
        }
        Ok(Value::Geo(Some(Rc::new(result))))
    }
    pub(super) fn freeze_bundle(
        &mut self,
        items: &Rc<Vec<(String, String, Value)>>,
        depth: usize,
    ) -> Result<Rc<Vec<(String, String, Value)>>> {
        ensure!(depth < 64, "simulation bundle nesting limit");
        let mut result = Vec::with_capacity(items.len());
        for (key, ty, value) in &**items {
            let value = match value {
                Value::Bundle(children) => Value::Bundle(self.freeze_bundle(children, depth + 1)?),
                Value::Field(f) if ty == "NodeSocketColor" => match &**f {
                    Field::Color(rgb, alpha) if self.is_const(rgb) && self.is_const(alpha) => {
                        let (Scalar::Vector([r, g, b]), Scalar::Float(a)) =
                            (self.constant(rgb)?, self.constant(alpha)?)
                        else {
                            bail!("invalid bundle color");
                        };
                        Value::Color([r, g, b, a])
                    }
                    Field::Color(rgb, alpha)
                        if matches!(
                            (&**rgb, &**alpha),
                            (Field::Attribute(..), Field::Attribute(..))
                        ) =>
                    {
                        value.clone()
                    }
                    _ => bail!("cannot bake a computed color field in bundle item '{key}'"),
                },
                Value::Field(f) if self.is_const(f) => literal(self.constant(f)?),
                Value::Field(f) if !matches!(&**f, Field::Attribute(..)) => {
                    bail!("cannot bake a computed field in bundle item '{key}'")
                }
                Value::Geo(_)
                | Value::Color(_)
                | Value::Matrix(_)
                | Value::Text(_)
                | Value::Rotation(_)
                | Value::Field(_) => value.clone(),
                _ => bail!("cannot bake socket type '{ty}' in bundle item '{key}'"),
            };
            result.push((key.clone(), ty.clone(), value));
        }
        Ok(Rc::new(result))
    }
    pub(super) fn state_value_node(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
        out: &Socket,
    ) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        match node.idname.as_str() {
            "FunctionNodeInputString" => {
                let storage = self.file.get(node.old).and_then(|v| v.follow("storage"))
                    .context("missing string node storage")?;
                let bytes = storage.data("string").unwrap_or_default();
                let text = std::str::from_utf8(bytes.split(|&byte| byte == 0).next().unwrap_or_default())
                    .context("invalid UTF-8 in string node")?;
                Ok(Value::Text(text.to_owned()))
            }
            "FunctionNodeStringLength" => {
                let text = self.text(frame, index, "String")?;
                Ok(literal(Scalar::Int(
                    text.split('\0').next().unwrap_or_default().chars().count() as i32,
                )))
            }
            "ShaderNodeRGB" => Ok(color_default(
                out,
                self.file
                    .get(out.old)
                    .and_then(|s| s.follow("default_value")),
            )),
            "NodeCombineBundle" => {
                let mut result = Vec::new();
                for input in node
                    .inputs
                    .iter()
                    .filter(|s| s.type_code >= 0 && s.flag & SOCK_UNAVAIL == 0)
                {
                    let value = self.input(frame, index, input)?;
                    result.push((input.name.clone(), input.idname.clone(), value));
                }
                Ok(Value::Bundle(Rc::new(result)))
            }
            "NodeSeparateBundle" => {
                let bundle = self.input(frame, index, find_input(node, &["Bundle"])?)?;
                let Value::Bundle(bundle) = bundle else {
                    bail!("expected bundle input");
                };
                if let Some((_, _, value)) = bundle
                    .iter()
                    .find(|(key, ty, _)| *key == out.name && *ty == out.idname)
                {
                    return Ok(value.clone());
                }
                default_value(out)
            }
            "FunctionNodeCombineTransform" => {
                let translation = self.field(frame, index, &["Translation"])?;
                let scale = self.field(frame, index, &["Scale"])?;
                let Value::Rotation(rotation) =
                    self.input(frame, index, find_input(node, &["Rotation"])?)?
                else {
                    bail!("expected rotation");
                };
                let (Scalar::Vector(translation), Scalar::Vector(scale)) =
                    (self.constant(&translation)?, self.constant(&scale)?)
                else {
                    bail!("expected constant transform vectors");
                };
                Ok(Value::Matrix(Mat4::from_scale_rotation_translation(
                    Vec3::from_array(scale),
                    rotation,
                    Vec3::from_array(translation),
                )))
            }
            "FunctionNodeSeparateTransform" => {
                let Value::Matrix(matrix) =
                    self.input(frame, index, find_input(node, &["Transform"])?)?
                else {
                    bail!("expected matrix");
                };
                if named(out, "Translation") {
                    return Ok(literal(Scalar::Vector(matrix.w_axis.truncate().to_array())));
                }
                let (scale, rotation, _) = matrix.to_scale_rotation_translation();
                if named(out, "Rotation") {
                    ensure!(rotation.is_finite(), "degenerate transform rotation");
                    Ok(Value::Rotation(rotation))
                } else {
                    Ok(literal(Scalar::Vector(scale.to_array())))
                }
            }
            _ => bail!("unsupported state value producer"),
        }
    }
}
