//! Function and texture nodes of a compositor or shader tree, evaluated by
//! the field interpreter with one row per pixel, or once for constants.

use super::*;
use std::borrow::Cow;

#[path = "field_shader_image.rs"]
pub(crate) mod shader_image;

pub(super) fn image_output(
    interp: &mut Interp<'_, '_>, frame: &Rc<Frame>, index: usize, output: &Socket, image: Rc<shader_image::ShaderImage>,
) -> Result<Value> {
    let co = interp.field(frame, index, &["Vector"])?;
    let alpha = |image: Rc<shader_image::ShaderImage>, co| gn_math::map_field(Kind::Float, vec![co],
        move |columns, _| Ok(Data::Float(vectors(&columns[0])?.iter().map(|&p| image.sample(p)[3]).collect())));
    if output.identifier == "Alpha" {
        return Ok(Value::Field(alpha(image, co)));
    }
    let a = alpha(image.clone(), co.clone());
    let rgb = gn_math::map_field(Kind::Vector, vec![co], move |columns, _| {
        Ok(Data::Vector(vectors(&columns[0])?.iter().map(|&p| {
            let [r, g, b, _] = image.sample(p);
            [r, g, b]
        }).collect()))
    });
    Ok(Value::Field(Rc::new(Field::Color(rgb, a))))
}

/// How a column of `[f32; 4]` rows enters or leaves the evaluation. A float,
/// integer or Boolean is in the first component.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKind {
    Float,
    Int,
    Bool,
    Vector,
    Color,
}

impl ColumnKind {
    /// The kind of a socket type code, for the types a column can hold.
    pub fn of_socket(type_code: i64) -> Option<Self> {
        Some(match type_code {
            0 => Self::Float,
            1 | 24 => Self::Vector,
            2 => Self::Color,
            4 => Self::Bool,
            6 | 15 => Self::Int,
            _ => return None,
        })
    }
}

/// One output socket of a node, with the input sockets that read columns
/// instead of their links.
#[derive(Clone)]
pub struct FieldNode {
    pub tree: u64,
    pub node: u64,
    pub output: u64,
    pub inputs: Vec<(u64, ColumnKind)>,
    pub constants: Vec<(u64, FieldValue)>,
}

#[derive(Clone)]
pub enum FieldValue {
    Object(u64),
    Font(u64),
    Text(String),
    Rotation(Quat),
    Matrix(Mat4),
}

pub enum FieldResult {
    Pixels(Vec<[f32; 4]>),
    Value(FieldValue),
}

pub enum FieldColumn<'a> {
    Single([f32; 4]),
    Pixels(Cow<'a, [[f32; 4]]>),
}

/// Evaluate `spec` on `rows` rows. `positions` answers unlinked texture
/// coordinates; without it they are zero.
pub fn evaluate_field_node(
    file: &Blend<'_>, spec: &FieldNode, columns: &[FieldColumn<'_>], positions: Option<Vec<[f32; 3]>>, rows: usize,
) -> Result<FieldResult> {
    ensure!(columns.len() == spec.inputs.len(), "missing node input columns");
    let mut geo = Geo { positions: positions.unwrap_or_else(|| vec![[0.0; 3]; rows]), complete: true, cloud: true, ..Geo::default() };
    ensure!(geo.positions.len() == rows, "coordinate count differs from the image");
    let mut overrides = HashMap::new();
    for (&(socket, kind), column) in spec.inputs.iter().zip(columns) {
        let value = match column {
            FieldColumn::Single(p) => match kind {
                ColumnKind::Float => literal(Scalar::Float(p[0])),
                ColumnKind::Int => literal(Scalar::Int(p[0] as i32)),
                ColumnKind::Bool => literal(Scalar::Bool(p[0] > 0.0)),
                ColumnKind::Vector => literal(Scalar::Vector([p[0], p[1], p[2]])),
                ColumnKind::Color => Value::Color(*p),
            },
            FieldColumn::Pixels(pixels) => {
                ensure!(pixels.len() == rows, "input column size differs from the image");
                field_column(&mut geo, socket, kind, pixels)
            }
        };
        overrides.insert(socket, value);
    }
    for (socket, constant) in &spec.constants {
        let value = match constant {
            FieldValue::Object(id) => Value::Object(*id),
            FieldValue::Font(id) => Value::Font(*id),
            FieldValue::Text(text) => Value::Text(text.clone()),
            FieldValue::Matrix(matrix) => Value::Matrix(*matrix),
            FieldValue::Rotation(rotation) => Value::Rotation(*rotation),
        };
        overrides.insert(*socket, value);
    }
    let geo = Rc::new(geo);
    let mut remaining = 256_000_000;
    let mut interp = new_interpreter(file, None, geo.clone(), &mut remaining, None, 0, None, None)?;
    interp.any_tree = true;
    interp.overrides = overrides;
    let root = interp.root_frame(spec.tree)?;
    let index = root.tree.nodes.iter().position(|n| n.old == spec.node).context("missing node")?;
    let value = interp.drive(|interp| interp.output(&root, index, spec.output))?;
    let out = root.tree.nodes[index].outputs.iter().find(|s| s.old == spec.output).context("missing output socket")?;
    field_rows(value, out, &geo, interp.remaining, rows)
}

fn field_column(geo: &mut Geo, socket: u64, kind: ColumnKind, column: &[[f32; 4]]) -> Value {
        let name = format!(".ba_px{socket}");
        let first = || column.iter().map(|p| p[0]);
        let xyz = || column.iter().map(|p| [p[0], p[1], p[2]]).collect::<Vec<_>>();
        let field = |name: &str, kind| Rc::new(Field::Attribute(name.to_owned(), kind));
        Value::Field(match kind {
            ColumnKind::Float => {
                geo.set_attr(&name, Domain::Point, Data::Float(first().collect()), Storage::Array);
                field(&name, Kind::Float)
            }
            ColumnKind::Int => {
                geo.set_attr(&name, Domain::Point, Data::Int(first().map(|v| v as i32).collect()), Storage::Array);
                field(&name, Kind::Int)
            }
            ColumnKind::Bool => {
                geo.set_attr(&name, Domain::Point, Data::Bool(first().map(|v| v > 0.0).collect()), Storage::Array);
                field(&name, Kind::Bool)
            }
            ColumnKind::Vector => {
                geo.set_attr(&name, Domain::Point, Data::Vector(xyz()), Storage::Array);
                field(&name, Kind::Vector)
            }
            ColumnKind::Color => {
                let alpha = format!(".ba_pxa{socket}");
                geo.set_attr(&name, Domain::Point, Data::Vector(xyz()), Storage::Array);
                geo.set_attr(&alpha, Domain::Point, Data::Float(column.iter().map(|p| p[3]).collect()), Storage::Array);
                Rc::new(Field::Color(field(&name, Kind::Vector), field(&alpha, Kind::Float)))
            }
        })
}

fn field_rows(value: Value, out: &Socket, geo: &Geo, remaining: &mut usize, rows: usize) -> Result<FieldResult> {
    let typed = |v| Ok(FieldResult::Value(v));
    Ok(FieldResult::Pixels(match value {
        Value::Field(field) => {
            if let Field::Color(rgb, alpha) = &*field {
                let rgb = evaluate_field(geo, Domain::Point, rgb, remaining)?;
                let alpha = evaluate_field(geo, Domain::Point, alpha, remaining)?;
                let (rgb, alpha) = (vectors(&rgb)?, floats(&alpha)?);
                rgb.iter().zip(alpha).map(|(&[r, g, b], &a)| [r, g, b, a]).collect()
            } else {
                let data = evaluate_field(geo, Domain::Point, &field, remaining)?;
                let w = if out.type_code == 2 { 1.0 } else { 0.0 };
                match &*data {
                    Data::Bool(v) => v.iter().map(|&v| [f32::from(u8::from(v)), 0.0, 0.0, 0.0]).collect(),
                    Data::Int(v) => v.iter().map(|&v| [v as f32, 0.0, 0.0, 0.0]).collect(),
                    Data::Float(v) if out.type_code == 2 => v.iter().map(|&v| [v, v, v, 1.0]).collect(),
                    Data::Float(v) => v.iter().map(|&v| [v, 0.0, 0.0, 0.0]).collect(),
                    Data::Vector(v) => v.iter().map(|&[x, y, z]| [x, y, z, w]).collect(),
                    Data::Matrix(v) if rows == 1 => return typed(FieldValue::Matrix(v[0])),
                    Data::Matrix(_) => bail!("varying matrices cannot be represented as color planes"),
                }
            }
        }
        Value::Color(color) => vec![color; rows],
        Value::Rotation(q) => return typed(FieldValue::Rotation(q)),
        Value::Matrix(m) => return typed(FieldValue::Matrix(m)),
        Value::Text(text) => return typed(FieldValue::Text(text)),
        Value::Object(id) => return typed(FieldValue::Object(id)),
        Value::Font(id) => return typed(FieldValue::Font(id)),
        _ => bail!("the node output cannot be an image"),
    }))
}

/// Parsed function-node trees and root sockets reusable across batches.
pub(crate) struct FieldInputs<'a> {
    file: &'a Blend<'a>,
    tree: u64,
    node: usize,
    trees: HashMap<u64, Rc<Tree>>,
    sockets: Vec<usize>,
    images: HashMap<u64, Rc<shader_image::ShaderImage>>,
}

impl<'a> FieldInputs<'a> {
    pub(crate) fn compile(file: &'a Blend<'a>, tree: u64, node: u64, sockets: &[&str]) -> Result<Self> {
        let mut remaining = 256_000_000;
        let mut interp = new_interpreter(file, None, Rc::new(Geo::default()), &mut remaining, None, 0, None, None)?;
        interp.any_tree = true;
        let root = interp.tree(tree)?;
        let node = *root.by_old.get(&node).context("missing field program output node")?;
        let sockets = sockets.iter().map(|name| root.nodes[node].inputs.iter()
            .position(|s| s.name == *name).with_context(|| format!("missing {name} input")))
            .collect::<Result<Vec<_>>>()?;
        let mut pending = vec![root];
        let mut visited = HashSet::from([tree]);
        while let Some(next) = pending.pop() {
            for node in &next.nodes {
                if matches!(node.idname.as_str(), "ShaderNodeGroup" | "GeometryNodeGroup") &&
                    node.id != 0 && visited.insert(node.id) && let Ok(tree) = interp.tree(node.id)
                {
                    pending.push(tree);
                }
            }
        }
        Ok(Self { file, tree, node, sockets, trees: std::mem::take(&mut interp.trees), images: HashMap::new() })
    }

    pub(crate) fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.trees.values().flat_map(|tree| tree.nodes.iter())
    }

    pub(crate) fn set_images(&mut self, images: impl IntoIterator<Item = (u64, shader_image::ShaderImage)>) {
        self.images.extend(images.into_iter().map(|(old, image)| (old, Rc::new(image))));
    }

    pub(crate) fn evaluate(
        &self, positions: Vec<[f32; 3]>,
        columns: impl IntoIterator<Item = (u64, ColumnKind, impl AsRef<[[f32; 4]]>)>,
    ) -> Result<Vec<Vec<[f32; 4]>>> {
        let rows = positions.len();
        let mut geo = Geo { positions, complete: true, cloud: true, ..Geo::default() };
        let mut overrides = HashMap::new();
        for (socket, kind, column) in columns {
            let column = column.as_ref();
            ensure!(column.len() == rows, "field column size differs from position count");
            overrides.insert(socket, field_column(&mut geo, socket, kind, column));
        }
        let geo = Rc::new(geo);
        let mut remaining = 256_000_000;
        let mut interp = new_interpreter(self.file, None, geo.clone(), &mut remaining, None, 0, None, None)?;
        interp.any_tree = true;
        interp.trees.clone_from(&self.trees);
        interp.overrides = overrides;
        interp.shader_images.clone_from(&self.images);
        let root = interp.root_frame(self.tree)?;
        self.sockets.iter().map(|&index| {
            let socket = &root.tree.nodes[self.node].inputs[index];
            let value = interp.drive(|interp| interp.input(&root, self.node, socket))?;
            match field_rows(value, socket, &geo, interp.remaining, rows)? {
                FieldResult::Pixels(pixels) => Ok(pixels),
                FieldResult::Value(FieldValue::Rotation(q)) => {
                    let [x, y, z] = gn_field_ops::rotation_angles(q);
                    Ok(vec![[x, y, z, 0.0]; rows])
                }
                FieldResult::Value(_) => bail!("the node input is not a color or a number"),
            }
        }).collect()
    }
}
