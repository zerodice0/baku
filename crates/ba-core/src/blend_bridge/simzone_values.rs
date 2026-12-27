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
            | "GeometryNodeSampleIndex"
            | "GeometryNodeSampleUVSurface"
            | "GeometryNodeSampleNearestSurface"
            | "GeometryNodeRaycast"
            | "GeometryNodeSwitch"
            | "GeometryNodeIndexSwitch"
            | "GeometryNodeMenuSwitch"
            | "GeometryNodeRepeatInput"
            | "GeometryNodeRepeatOutput"
            | "ShaderNodeMix"
            | "ShaderNodeMixRGB"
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
    } else if matches!(socket.type_code, 0 | 4 | 6) {
        literal(Scalar::Float(super::gn_math::luminance([value[0], value[1], value[2]])))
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

pub(super) fn valid_bundle_key(key: &str) -> bool {
    !key.is_empty() && key.trim() == key && !key.contains(|c| "/*&|\"^~!,{}()+$#@[];:?<>.-%\\=".contains(c))
}

impl Interp<'_, '_> {
    pub(super) fn geometry_bundle(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let mut geo = self.geo(frame,index,&["Geometry"])?;
        let node = &frame.tree.nodes[index];
        let bundle = if node.idname == "GeometryNodeSetGeometryBundle" {
            let Value::Bundle(bundle) = self.input(frame,index,find_input(node,&["Bundle"])?)? else {
                bail!("expected bundle input");
            };
            bundle
        } else {
            if out.identifier == "Bundle" {
                return Ok(Value::Bundle(geo.as_ref().map(|g| g.bundle.0.clone()).unwrap_or_default()));
            }
            if !self.bool_input(frame,index,"Remove")? { return Ok(Value::Geo(geo)); }
            Rc::default()
        };
        if bundle.is_empty() && geo.as_ref().is_none_or(|g| g.bundle.0.is_empty()) {
            return Ok(Value::Geo(geo));
        }
        let geo = geo.get_or_insert_with(|| Rc::new(Geo::default()));
        if !Rc::ptr_eq(&geo.bundle.0,&bundle) {
            if Rc::strong_count(geo) > 1 { charge(self.remaining,geo.size())?; }
            Rc::make_mut(geo).bundle = GeometryBundle(bundle);
        }
        Ok(Value::Geo(Some(geo.clone())))
    }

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
        let data_type = self.storage_int(
            &frame.tree.nodes[index], "NodeGeometryStoreNamedAttribute", "data_type",
        )?;
        let name = self.text(frame, index, "Name")?;
        if !procedural_attribute_name(&name) || matches!(name.as_str(),
            "position" | "material_index" | "sharp_face" | "sharp_edge" | "custom_normal")
        {
            return Ok(Value::Geo(Some(geo.clone())));
        }
        let selection = self.field(frame, index, &["Selection"])?;
        let socket = find_input(&frame.tree.nodes[index], &["Value"])?;
        let (rgb, alpha) = color_fields(self.input(frame,index,socket)?)?;
        self.store_named_columns(geo, raw_domain, &selection, &[
            (format!(".ba_col_rgb.{name}"), rgb),
            (format!(".ba_col_a.{name}"), alpha),
            (format!(".ba_col_byte.{name}"), Rc::new(Field::Const(Scalar::Bool(data_type == 17)))),
        ])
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
                Value::Field(f) if f.kind() == Kind::Matrix && self.is_const(f) => {
                    Value::Matrix(self.constant_matrix(f)?)
                }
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
                let length = |text: &str| Scalar::Int(text.split('\0').next().unwrap_or_default().chars().count() as i32);
                let socket = find_input(node, &["String"])?;
                match self.input(frame, index, socket)? {
                    Value::Text(text) => Ok(literal(length(&text))),
                    Value::List(items, _) => Ok(Value::List(Rc::new(items.iter().map(|item| match item {
                        Value::Text(text) => Ok(literal(length(text))),
                        _ => bail!("expected a string input"),
                    }).collect::<Result<_>>()?), 6)),
                    _ => bail!("expected a string input"),
                }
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
                    .filter(|s| s.type_code >= 0 && s.flag & SOCK_UNAVAIL == 0 && valid_bundle_key(&s.name))
                {
                    if result.iter().any(|(key,_,_)| *key == input.name) { continue; }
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
                let rotation = match self.input(frame, index, find_input(node, &["Rotation"])?)? {
                    Value::Rotation(q) => Rc::new(Field::Const(Scalar::Vector(gn_field_ops::rotation_angles(q)))),
                    Value::Field(f) => f,
                    _ => bail!("expected rotation"),
                };
                Ok(Value::Field(Rc::new(Field::Matrix(gn_field_ops::MatrixField::Compose([
                    self.field(frame, index, &["Translation"])?,
                    rotation,
                    self.field(frame, index, &["Scale"])?,
                ])))))
            }
            "FunctionNodeSeparateTransform" => {
                use gn_field_ops::MatrixPart;
                let part = if named(out, "Translation") { MatrixPart::Translation }
                    else if named(out, "Rotation") { MatrixPart::Rotation }
                    else { MatrixPart::Scale };
                Ok(Value::Field(Rc::new(Field::Matrix(gn_field_ops::MatrixField::Part(
                    self.field(frame, index, &["Transform"])?, part,
                )))))
            }
            _ => bail!("unsupported state value producer"),
        }
    }
}
