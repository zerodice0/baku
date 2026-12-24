//! Grease Pencil layer geometry in the Geometry Nodes interpreter. Drawings
//! are shared curve components, not tessellated stroke meshes.
use super::*;
use ba_blend::grease_pencil as gp;
use mesh_nodes::{Attr, Instances};

#[derive(Clone, Debug, PartialEq)]
pub(in crate::blend_bridge) struct Layer {
    pub name: String,
    pub opacity: f32,
    pub blend_mode: i8,
    pub transform: Mat4,
    pub strokes: Option<Rc<Geo>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::blend_bridge) struct Layers {
    pub rows: Vec<Layer>,
    pub attrs: Vec<Attr>,
}

impl Layers {
    pub(super) fn proxy(&self) -> Rc<Geo> {
        Rc::new(Geo {
            positions: self
                .rows
                .iter()
                .map(|layer| layer.transform.w_axis.truncate().to_array())
                .collect(),
            attrs: self.attrs.clone(),
            complete: true,
            ..Geo::default()
        })
    }

    pub(super) fn element(&self, index: usize) -> Rc<Geo> {
        Rc::new(Geo {
            layers: Some(Rc::new(Self {
                rows: vec![self.rows[index].clone()],
                attrs: self
                    .attrs
                    .iter()
                    .map(|a| Attr {
                        data: a.data.gather(&[index]),
                        ..a.clone()
                    })
                    .collect(),
            })),
            complete: true,
            ..Geo::default()
        })
    }

    pub(super) fn set(&mut self, name: &str, data: Data, storage: Storage) {
        debug_assert_eq!(data.len(), self.rows.len());
        if let Some(a) = self.attrs.iter_mut().find(|a| a.name == name) {
            a.data = data;
            a.storage = storage;
        } else {
            self.attrs.push(Attr {
                name: name.to_owned(),
                domain: Domain::Point,
                data,
                storage,
            });
        }
    }
}

fn read_attr(
    attr: gp::Attribute<'_>,
    n: usize,
    domain: Domain,
    attrs: &mut Vec<Attr>,
    budget: &mut usize,
) -> Result<()> {
    charge(budget, n)?;
    let storage = if attr.single() {
        Storage::Single
    } else {
        Storage::Array
    };
    let mut add = |name: String, data: Data| {
        attrs.push(Attr {
            name,
            domain,
            data,
            storage,
        })
    };
    let data = match attr.kind.name() {
        "BOOLEAN" => Data::Bool(
            (0..n)
                .map(|i| attr.int(i).map(|v| v != 0))
                .collect::<Option<_>>()
                .context("invalid grease pencil boolean attribute")?,
        ),
        "INT" | "INT8" => Data::Int(
            (0..n)
                .map(|i| attr.int(i))
                .collect::<Option<_>>()
                .context("invalid grease pencil integer attribute")?,
        ),
        "FLOAT" => Data::Float(
            (0..n)
                .map(|i| attr.float::<1>(i).map(|v| v[0]))
                .collect::<Option<_>>()
                .context("invalid grease pencil float attribute")?,
        ),
        "FLOAT_VECTOR" => Data::Vector(
            (0..n)
                .map(|i| attr.float::<3>(i))
                .collect::<Option<_>>()
                .context("invalid grease pencil vector attribute")?,
        ),
        "FLOAT_COLOR" => {
            let rgba = (0..n)
                .map(|i| attr.float::<4>(i))
                .collect::<Option<Vec<_>>>()
                .context("invalid grease pencil color attribute")?;
            add(
                format!(".ba_col_rgb.{}", attr.name),
                Data::Vector(rgba.iter().map(|&[r, g, b, _]| [r, g, b]).collect()),
            );
            add(
                format!(".ba_col_a.{}", attr.name),
                Data::Float(rgba.into_iter().map(|v| v[3]).collect()),
            );
            return Ok(());
        }
        ty => bail!("unsupported grease pencil attribute '{}' ({ty})", attr.name),
    };
    add(attr.name.to_owned(), data);
    Ok(())
}

fn stroke_geometry(
    drawing: ba_blend::Value<'_>,
    materials: &[u64],
    budget: &mut usize,
) -> Result<Option<Rc<Geo>>> {
    ensure!(
        drawing.ty() == gp::DRAWING,
        "unsupported grease pencil drawing reference"
    );
    let (points, curves) = gp::counts(drawing).context("invalid grease pencil drawing counts")?;
    if curves == 0 {
        return Ok(None);
    }
    charge(budget, points)?;
    let layout = mesh_nodes::CurveLayout {
        ends: gp::offsets(drawing)
            .context("invalid grease pencil stroke offsets")?
            .into_iter()
            .skip(1)
            .collect(),
        cyclic: vec![false; curves],
    };
    let mut out = Geo {
        curves: Some(layout),
        materials: materials.to_vec(),
        complete: true,
        ..Geo::default()
    };
    for attr in gp::attributes(drawing, gp::GEOMETRY) {
        match attr.name {
            "position" => {
                out.positions = (0..points)
                    .map(|i| attr.float(i))
                    .collect::<Option<_>>()
                    .context("missing grease pencil point")?
            }
            "cyclic" => {
                out.curves.as_mut().expect("curve layout").cyclic = (0..curves)
                    .map(|i| attr.int(i).map(|v| v != 0))
                    .collect::<Option<_>>()
                    .context("missing grease pencil cyclic attribute")?
            }
            _ => {
                let (len, domain) = match attr.domain {
                    0 => (points, Domain::Point),
                    4 => (curves, Domain::Face),
                    _ => bail!("unsupported grease pencil stroke domain"),
                };
                read_attr(attr, len, domain, &mut out.attrs, budget)?;
            }
        }
    }
    ensure!(
        out.positions.len() == points,
        "missing grease pencil positions"
    );
    out.check()?;
    Ok(Some(Rc::new(out)))
}

pub(super) fn read_layers(
    data: ba_blend::Value<'_>,
    frame: i32,
    budget: &mut usize,
) -> Result<Geo> {
    let root = data
        .follow("root_group_ptr")
        .context("missing grease pencil root group")?;
    let materials: Vec<_> = data
        .pointers("material_array")
        .take(data.int("material_array_num").clamp(0, 32767) as usize)
        .collect();
    let mut layers = Layers::default();
    let mut cache = HashMap::new();
    for layer in gp::nodes(root).into_iter().filter(|l| l.ty() == gp::LAYER) {
        charge(budget, 1)?;
        ensure!(
            layer.ptr("parent") == 0,
            "unsupported object-parented grease pencil layer"
        );
        let rotation = euler(layer.floats("rotation"));
        let transform = Mat4::from_scale_rotation_translation(
            layer.floats::<3>("scale").into(),
            rotation,
            layer.floats::<3>("translation").into(),
        );
        let strokes = if let Some(drawing) =
            gp::frame_at(layer, frame).and_then(|f| gp::drawing_at(data, f.index))
        {
            if let Some(strokes) = cache.get(&drawing.old()) {
                Option::<Rc<Geo>>::clone(strokes)
            } else {
                let strokes = stroke_geometry(drawing, &materials, budget)?;
                cache.insert(drawing.old(), strokes.clone());
                strokes
            }
        } else {
            None
        };
        layers.rows.push(Layer {
            name: layer.string("base.name").to_owned(),
            opacity: layer.float("opacity"),
            blend_mode: layer.int("blend_mode") as i8,
            transform,
            strokes,
        });
    }
    for attr in gp::attributes(data, gp::LAYER_ATTRIBUTES) {
        read_attr(
            attr,
            layers.rows.len(),
            Domain::Point,
            &mut layers.attrs,
            budget,
        )?;
    }
    Ok(Geo {
        layers: Some(Rc::new(layers)),
        materials,
        complete: true,
        ..Geo::default()
    })
}

pub(super) fn join(parts: &[Rc<Geo>], budget: &mut usize) -> Result<Geo> {
    let mut out = Layers::default();
    let mut materials = Vec::new();
    let mut schemas = std::collections::BTreeMap::new();
    let mut names = HashSet::new();
    for part in parts {
        let layers = part.layers.as_ref().context("joining non-layer geometry")?;
        for &mat in &part.materials {
            if !materials.contains(&mat) {
                materials.push(mat);
            }
        }
        for attr in &layers.attrs {
            let kind = attr.data.kind();
            schemas
                .entry(attr.name.as_str())
                .and_modify(|k: &mut Kind| *k = (*k).max(kind))
                .or_insert(kind);
        }
        charge(budget, layers.rows.len())?;
        for layer in &layers.rows {
            let mut layer = layer.clone();
            if !names.insert(layer.name.clone()) {
                let base = layer.name.clone();
                for i in 1..=parts.len() + out.rows.len() {
                    layer.name = format!("{base}.{i:03}");
                    if names.insert(layer.name.clone()) {
                        break;
                    }
                }
            }
            out.rows.push(layer);
        }
    }
    for (name, kind) in schemas {
        charge(budget, out.rows.len())?;
        let mut data = Data::zeros(kind, 0);
        for part in parts {
            let layers = part.layers.as_ref().expect("layer geometry");
            if let Some(attr) = layers.attrs.iter().find(|a| a.name == name) {
                data.append(&attr.data.convert(kind));
            } else {
                data.append(&Data::zeros(kind, layers.rows.len()));
            }
        }
        out.set(name, data, Storage::Array);
    }
    Ok(Geo {
        materials,
        layers: Some(Rc::new(out)),
        complete: true,
        ..Geo::default()
    })
}

impl Interp<'_, '_> {
    pub(super) fn grease_to_curves(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(geo) = self.geo(frame, index, &["Grease Pencil"])? else {
            return Ok(Value::Geo(None));
        };
        let Some(geo) = simzone_components::select_component(
            &geo,
            simzone_components::Component::Layers,
            self.remaining,
        )?
        else {
            return Ok(Value::Geo(None));
        };
        let layers = geo.layers.as_ref().expect("grease pencil component");
        let selection = self.field(frame, index, &["Selection"])?;
        let as_instances = self.bool_input(frame, index, "Layers as Instances")?;
        let proxy = layers.proxy();
        let selected = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals)
            .bools(&selection)?;
        let rows: Vec<_> = selected
            .iter()
            .enumerate()
            .filter_map(|(i, &keep)| keep.then_some(i))
            .collect();
        if rows.is_empty() {
            return Ok(Value::Geo(None));
        }
        charge(self.remaining, rows.len())?;
        let mut attrs = layers
            .attrs
            .iter()
            .filter(|a| a.name != "opacity")
            .map(|a| Attr {
                data: a.data.gather(&rows),
                ..a.clone()
            })
            .collect::<Vec<_>>();
        attrs.push(Attr {
            name: "opacity".into(),
            domain: Domain::Point,
            storage: Storage::Array,
            data: Data::Float(rows.iter().map(|&i| layers.rows[i].opacity).collect()),
        });
        let instances = Instances {
            handles: (0..rows.len() as i32).collect(),
            references: rows
                .iter()
                .map(|&i| layers.rows[i].strokes.clone())
                .collect(),
            transforms: rows.iter().map(|&i| layers.rows[i].transform).collect(),
            attrs,
        };
        if as_instances {
            Ok(Value::Geo(Some(Rc::new(Geo {
                complete: true,
                instances: Some(instances),
                ..Geo::default()
            }))))
        } else {
            let curves = super::super::gn_instances::realize_instances(&instances, self.remaining)?;
            Ok(Value::Geo(Some(Rc::new(curves))))
        }
    }
}
