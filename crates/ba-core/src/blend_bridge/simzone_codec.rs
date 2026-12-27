//! Blender 5.3 bake v3: JSON items and little-endian attribute blob slices.
use super::*;
#[path = "simzone_mix.rs"]
mod mix;
use mesh_nodes::Attr;
use serde_json::{Map, Value as Json, json};

const MAX_ELEMENTS: usize = 16_000_000;
pub(super) const MAX_BLOB_BYTES: usize = 256 << 20;
const MAX_META_BYTES: usize = 16 << 20;
const MAX_FILES: usize = 100_000;

#[derive(Default)]
pub(crate) struct Files {
    pub meta: Vec<(String, Vec<u8>)>,
    pub blobs: Vec<(String, Vec<u8>)>,
}

struct Writer {
    name: String,
    blob: Vec<u8>,
    anonymous: HashMap<String, String>,
}

fn type_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Bool => "BOOLEAN",
        Kind::Int => "INT",
        Kind::Float => "FLOAT",
        Kind::Vector => "FLOAT_VECTOR",
        Kind::Matrix => "FLOAT4X4",
    }
}

fn domain_name(domain: Domain) -> &'static str {
    match domain {
        Domain::Point => "POINT",
        Domain::Edge => "EDGE",
        Domain::Face => "FACE",
        Domain::Corner => "CORNER",
    }
}

impl Writer {
    fn blob(&mut self, bytes: impl IntoIterator<Item = u8>) -> Json {
        let start = self.blob.len();
        self.blob.extend(bytes);
        json!({"name":self.name,"start":start,"size":self.blob.len()-start})
    }

    fn attr(
        &mut self,
        attrs: &mut Vec<Json>,
        name: &str,
        domain: &str,
        ty: &str,
        single: bool,
        bytes: impl IntoIterator<Item = u8>,
    ) {
        let mut item =
            json!({"name": name, "domain": domain, "type": ty, "data": self.blob(bytes)});
        if single {
            item["storage_type"] = json!("SINGLE");
        }
        attrs.push(item);
    }

    fn data_attr(&mut self, attrs: &mut Vec<Json>, name: &str, domain: &str, attr: &Attr) {
        let single = attr.storage == Storage::Single && attr.data.is_uniform();
        let count = if single { 1 } else { attr.data.len() };
        let ty = type_name(attr.data.kind());
        match &attr.data {
            Data::Bool(v) => self.attr(
                attrs,
                name,
                domain,
                ty,
                single,
                v.iter().take(count).map(|&v| u8::from(v)),
            ),
            Data::Int(v) => self.attr(
                attrs,
                name,
                domain,
                ty,
                single,
                v.iter().take(count).flat_map(|v| v.to_le_bytes()),
            ),
            Data::Float(v) => self.attr(
                attrs,
                name,
                domain,
                ty,
                single,
                v.iter().take(count).flat_map(|v| v.to_le_bytes()),
            ),
            Data::Vector(v) => self.attr(
                attrs,
                name,
                domain,
                ty,
                single,
                v.iter().take(count).flatten().flat_map(|v| v.to_le_bytes()),
            ),
            Data::Matrix(v) => self.attr(attrs, name, domain, ty, single,
                v.iter().take(count).flat_map(|m| m.to_cols_array()).flat_map(f32::to_le_bytes)),
        }
    }

    fn stored_attr(&mut self, attrs: &mut Vec<Json>, all: &[Attr], attr: &Attr, domain: &str) {
        if let Some(name) = attr.name.strip_prefix(".ba_col_rgb.") {
            let Some(name) = self.stored_name(name) else {
                return;
            };
            let Some(alpha) = all.iter().find(|a| {
                a.domain == attr.domain
                    && a.name.strip_prefix(".ba_col_a.") == attr.name.strip_prefix(".ba_col_rgb.")
            }) else {
                return;
            };
            let (Data::Vector(rgb), Data::Float(alpha)) = (&attr.data, &alpha.data) else {
                return;
            };
            self.attr(
                attrs,
                &name,
                domain,
                "FLOAT_COLOR",
                false,
                rgb.iter().zip(alpha).flat_map(|(&[r, g, b], &a)| {
                    [r, g, b, a].into_iter().flat_map(f32::to_le_bytes)
                }),
            );
            return;
        }
        if attr.name.starts_with(".ba_") {
            return;
        }
        if all.iter().any(|a| {
            a.domain == attr.domain
                && a.name.strip_prefix(".ba_col_rgb.") == Some(attr.name.as_str())
        }) {
            return;
        }
        if let Some(name) = self.stored_name(&attr.name) {
            if matches!(
                name.as_str(),
                "curve_type"
                    | "knots_mode"
                    | "nurbs_order"
                    | "handle_type_left"
                    | "handle_type_right"
            ) && let Data::Int(data) = &attr.data
            {
                let single = attr.storage == Storage::Single && attr.data.is_uniform();
                let count = if single { 1 } else { data.len() };
                self.attr(
                    attrs,
                    &name,
                    domain,
                    "INT8",
                    single,
                    data.iter().take(count).map(|&v| v as i8 as u8),
                );
            } else {
                self.data_attr(attrs, &name, domain, attr);
            }
        }
    }

    fn stored_name(&self, name: &str) -> Option<String> {
        if name.starts_with(".anon.") {
            self.anonymous.get(name).cloned()
        } else {
            Some(name.to_owned())
        }
    }

    fn geometry(&mut self, file: &Blend<'_>, geo: &Geo, depth: usize) -> Result<Json> {
        ensure!(depth < 64, "bake geometry nesting limit");
        ensure!(
            geo.unmodeled.is_empty() && !geo.custom_normals,
            "bake cannot encode the geometry's unmodeled attribute layers"
        );
        ensure!(
            geo.groups.is_empty() && geo.weights.is_empty(),
            "bake cannot encode deform weights"
        );
        let mut result = json!({});
        if geo.instances.is_none() || simzone_components::has_component(geo) {
            let mut attrs = Vec::new();
            self.attr(
                &mut attrs,
                "position",
                "POINT",
                "FLOAT_VECTOR",
                false,
                geo.positions.iter().flatten().flat_map(|v| v.to_le_bytes()),
            );
            let mut materials = Vec::new();
            for &id in &geo.materials {
                if id == 0 {
                    materials.push(Json::Null);
                    continue;
                }
                let material = file
                    .get(id)
                    .filter(|id| id.ty() == "Material")
                    .context("missing bake material")?;
                ensure!(
                    material.ptr("id.lib") == 0,
                    "baking linked material references is unsupported"
                );
                materials.push(json!({"name":material.id_name()}));
            }
            for attr in &geo.attrs {
                let domain = if geo.curves.is_some() && attr.domain == Domain::Face {
                    "CURVE"
                } else {
                    domain_name(attr.domain)
                };
                self.stored_attr(&mut attrs, &geo.attrs, attr, domain);
            }
            if let Some(layers) = &geo.layers {
                let rows = layers
                    .rows
                    .iter()
                    .map(|layer| {
                        let strokes = if let Some(strokes) = &layer.strokes {
                            self.geometry(file, strokes, depth + 1)?["curves"].take()
                        } else {
                            json!({"num_points":0,"num_curves":0,"attributes":[]})
                        };
                        Ok(json!({"name":layer.name,"strokes":strokes}))
                    })
                    .collect::<Result<Vec<Json>>>()?;
                let opacities = self.blob(layers.rows.iter().flat_map(|l| l.opacity.to_le_bytes()));
                let blend_modes = self.blob(layers.rows.iter().map(|l| l.blend_mode as u8));
                let transforms = self.blob(layers.rows.iter().flat_map(|l| {
                    l.transform
                        .to_cols_array()
                        .into_iter()
                        .flat_map(f32::to_le_bytes)
                }));
                let mut attributes = Vec::new();
                for attr in &layers.attrs {
                    self.stored_attr(&mut attributes, &layers.attrs, attr, "LAYER");
                }
                result["grease_pencil"] = json!({"layers":rows,"opacities":opacities,"blend_modes":blend_modes,"transforms":transforms,"layer_attributes":attributes,"materials":materials,"order_3d":layers.order_3d});
            } else if let Some(volume) = &geo.volume {
                result["volume"] = match volume {
                    gn_volume::VolumeComponent::Archive { bytes,.. } => {
                        ensure!(bytes.len() <= MAX_BLOB_BYTES && bytes.starts_with(b" BDV"),"invalid baked OpenVDB archive");
                        json!({"vdb":self.blob(bytes.iter().copied()),"materials":materials})
                    }
                    gn_volume::VolumeComponent::Grids(grids) => {
                        let bytes = gn_volume_codec::encode(grids,true,MAX_BLOB_BYTES)?;
                        json!({"baku_grid":self.blob(bytes.into_iter()),"materials":materials})
                    }
                };
            } else if let Some(curves) = &geo.curves {
                let count = curves.ends.len();
                let mut component = json!({"num_points":geo.positions.len(),"num_curves":count,"materials":materials});
                if count != 0 {
                    component["curve_offsets"] = self.blob(
                        std::iter::once(0)
                            .chain(curves.ends.iter().map(|&n| n as i32))
                            .flat_map(i32::to_le_bytes),
                    );
                    if curves.cyclic.iter().any(|&value| value) {
                        self.attr(
                            &mut attrs,
                            "cyclic",
                            "CURVE",
                            "BOOLEAN",
                            false,
                            curves.cyclic.iter().map(|&value| u8::from(value)),
                        );
                    }
                }
                if !curves.knots.is_empty() {
                    component["baku_custom_knots"] = json!(curves.knots.iter().map(|(&curve,knots)| {
                        let data=self.blob(knots.iter().flat_map(|v|v.to_le_bytes()));
                        json!({"curve":curve,"count":knots.len(),"data":data})
                    }).collect::<Vec<_>>());
                }
                component["attributes"] = json!(attrs);
                result["curves"] = component;
            } else if geo.cloud {
                result["pointcloud"] = json!({"type":0,"num_points":geo.positions.len(),"materials":materials,"attributes":attrs});
            } else {
                let mut component = json!({"num_vertices":geo.positions.len(),"num_edges":geo.edges.len(),"num_corners":geo.corner_verts.len(),"num_polygons":geo.face_count(),"materials":materials});
                if !geo.edges.is_empty() {
                    self.attr(
                        &mut attrs,
                        ".edge_verts",
                        "EDGE",
                        "INT32_2D",
                        false,
                        geo.edges.iter().flatten().flat_map(|v| v.to_le_bytes()),
                    );
                }
                if !geo.corner_verts.is_empty() {
                    self.attr(
                        &mut attrs,
                        ".corner_vert",
                        "CORNER",
                        "INT",
                        false,
                        geo.corner_verts.iter().flat_map(|v| v.to_le_bytes()),
                    );
                    self.attr(
                        &mut attrs,
                        ".corner_edge",
                        "CORNER",
                        "INT",
                        false,
                        geo.corner_edges.iter().flat_map(|v| v.to_le_bytes()),
                    );
                    component["poly_offsets"] =
                        self.blob(geo.face_offsets.iter().flat_map(|v| v.to_le_bytes()));
                }
                component["attributes"] = json!(attrs);
                result["mesh"] = component;
            }
        }
        for component in &geo.components {
            let extra = self.geometry(file, component, depth + 1)?;
            result.as_object_mut().expect("geometry dictionary").extend(
                extra
                    .as_object()
                    .expect("geometry dictionary")
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
        }
        if let Some(instances) = &geo.instances {
            let mut refs = Vec::new();
            for geo in &instances.references {
                refs.push(match geo {
                    Some(geo) => self.geometry(file, geo, depth + 1)?,
                    None => json!({}),
                });
            }
            let mut attrs = Vec::new();
            self.attr(
                &mut attrs,
                ".reference_index",
                "INSTANCE",
                "INT",
                false,
                instances.handles.iter().flat_map(|v| v.to_le_bytes()),
            );
            self.attr(
                &mut attrs,
                "instance_transform",
                "INSTANCE",
                "FLOAT4X4",
                false,
                instances.transforms.iter().flat_map(|matrix| {
                    matrix
                        .to_cols_array()
                        .into_iter()
                        .flat_map(f32::to_le_bytes)
                }),
            );
            for attr in &instances.attrs {
                self.stored_attr(&mut attrs, &instances.attrs, attr, "INSTANCE");
            }
            result["instances"] = json!({"num_instances":instances.handles.len(),"references":refs,"attributes":attrs});
        }
        ensure!(self.blob.len() <= MAX_BLOB_BYTES, "bake blob size limit");
        Ok(result)
    }

    fn value(&mut self, file: &Blend<'_>, value: &Value, depth: usize) -> Result<Json> {
        ensure!(depth < 64, "baked bundle nesting limit");
        Ok(match value {
            Value::Color(rgba) => json!({"type":"FLOAT_COLOR","data":rgba}),
            Value::Matrix(m) => json!({"type":"FLOAT4X4","data":m.to_cols_array()}),
            Value::Bundle(items) => {
                let items=items.iter().map(|(key,ty,value)|Ok(json!({"key":key,"socket_idname":ty,"value":self.value(file,value,depth+1)?}))).collect::<Result<Vec<Json>>>()?;
                json!({"type":"BUNDLE","items":items})
            }
            Value::Geo(None) => json!({"type":"GEOMETRY","data":{}}),
            Value::Geo(Some(geo)) => json!({"type":"GEOMETRY","data":self.geometry(file,geo,0)?}),
            Value::Text(text) => json!({"type":"STRING","data":text}),
            Value::Rotation(q) => json!({"type":"QUATERNION","data":[q.w,q.x,q.y,q.z]}),
            Value::Field(f) => match &**f {
                Field::Const(Scalar::Int(v)) => json!({"type":"INT","data":v}),
                Field::Const(Scalar::Bool(v)) => json!({"type":"BOOLEAN","data":v}),
                Field::Const(Scalar::Float(v)) => json!({"type":"FLOAT","data":v}),
                Field::Const(Scalar::Vector(v)) => json!({"type":"FLOAT_VECTOR","data":v}),
                Field::Color(rgb, _) => {
                    let name =
                        color_field_name(rgb).context("bake contains an uncaptured color field")?;
                    json!({"type":"ATTRIBUTE","name":self.anonymous.get(name).map_or(name,String::as_str),"data_type":"FLOAT_COLOR"})
                }
                Field::Attribute(name, kind) => {
                    json!({"type":"ATTRIBUTE","name":self.anonymous.get(name).unwrap_or(name),"data_type":type_name(*kind)})
                }
                _ => bail!("bake state contains an uncaptured field"),
            },
            _ => bail!("unsupported bake socket value"),
        })
    }
}

fn color_field_name(rgb: &Field) -> Option<&str> {
    let Field::Attribute(name, Kind::Vector) = rgb else {
        return None;
    };
    name.strip_prefix(".ba_col_rgb.")
}

fn collect_fields<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::Field(f) => {
            let name = match &**f {
                Field::Attribute(name, _) => Some(name.as_str()),
                Field::Color(rgb, _) => color_field_name(rgb),
                _ => None,
            };
            if let Some(name) = name.filter(|s| s.starts_with(".anon.")) {
                out.push(name);
            }
        }
        Value::Bundle(items) => {
            for (_, _, value) in &**items {
                collect_fields(value, out);
            }
        }
        _ => {}
    }
}

pub(super) fn encode(
    file: &Blend<'_>,
    values: &Values,
    names: &HashMap<String, String>,
    frame: f32,
    files: &mut Files,
) -> Result<()> {
    let prefix = format!("{frame:011.5}").replace('.', "_");
    let mut writer = Writer {
        name: format!("{prefix}.blob"),
        blob: Vec::new(),
        anonymous: HashMap::new(),
    };
    let mut fields = Vec::new();
    for value in values.values() {
        collect_fields(value, &mut fields);
    }
    fields.sort_unstable();
    for name in fields {
        if !writer.anonymous.contains_key(name) {
            writer
                .anonymous
                .insert(name.to_owned(), format!(".bake_{}", writer.anonymous.len()));
        }
    }
    let mut items = Map::new();
    for (id, value) in values {
        let mut item = writer.value(file, value, 0)?;
        let key = id
            .strip_prefix("Item_")
            .context("invalid bake item identifier")?;
        if let Some(name) = names.get(id) {
            item["value_name"] = json!(name);
        }
        items.insert(key.to_owned(), item);
    }
    let meta = serde_json::to_vec(&json!({"version":3,"items":items}))?;
    ensure!(meta.len() <= MAX_META_BYTES, "bake metadata size limit");
    files.meta.push((format!("{prefix}.json"), meta));
    if !writer.blob.is_empty() {
        files.blobs.push((writer.name, writer.blob));
    }
    Ok(())
}

fn count(value: &Json, name: &str) -> Result<usize> {
    let n = usize::try_from(
        value[name]
            .as_u64()
            .with_context(|| format!("invalid bake {name}"))?,
    )?;
    ensure!(n <= MAX_ELEMENTS, "bake element limit");
    Ok(n)
}
fn label<'a>(value: &'a Json, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("missing bake {key}"))
}

struct Reader<'a, 'f> {
    file: &'f Blend<'a>,
    load: &'f mut dyn FnMut(&str) -> Result<Vec<u8>>,
    loaded: HashMap<String, Vec<u8>>,
    used: usize,
    remaining: &'f mut usize,
    prefix: String,
}

impl Reader<'_, '_> {
    fn blob(&mut self, item: &Json, expected: usize) -> Result<&[u8]> {
        let start = usize::try_from(item["start"].as_u64().context("invalid bake blob offset")?)?;
        let size = usize::try_from(item["size"].as_u64().context("invalid bake blob size")?)?;
        ensure!(
            size == expected && size <= MAX_BLOB_BYTES,
            "bake blob length mismatch"
        );
        charge(self.remaining, size.div_ceil(4))?;
        let end = start
            .checked_add(size)
            .context("bake blob range overflow")?;
        let name = label(item, "name")?;
        ensure!(file_name(name), "invalid bake blob file name");
        if !self.loaded.contains_key(name) {
            let bytes = (self.load)(name)?;
            self.used = self
                .used
                .checked_add(bytes.len())
                .context("bake blob file size overflow")?;
            ensure!(self.used <= MAX_BLOB_BYTES, "bake blob total size limit");
            self.loaded.insert(name.to_owned(), bytes);
        }
        self.loaded[name]
            .get(start..end)
            .context("truncated bake blob")
    }

    fn array<T: Copy>(
        &mut self,
        item: &Json,
        len: usize,
        width: usize,
        single: bool,
        parse: impl Fn(&[u8]) -> T,
    ) -> Result<Vec<T>> {
        let stored = if single { 1 } else { len };
        charge(self.remaining, len)?;
        let bytes = self.blob(
            item,
            stored
                .checked_mul(width)
                .context("bake array size overflow")?,
        )?;
        if single {
            Ok(vec![parse(bytes); len])
        } else {
            Ok(bytes.chunks_exact(width).map(parse).collect())
        }
    }

    fn attr_data(&mut self, item: &Json, len: usize) -> Result<Data> {
        let single = item["storage_type"].as_str() == Some("SINGLE");
        let data = &item["data"];
        Ok(match label(item, "type")? {
            "BOOLEAN" => Data::Bool(self.array(data, len, 1, single, |b| b[0] != 0)?),
            "INT" => Data::Int(self.array(data, len, 4, single, i32_from)?),
            "INT8" => Data::Int(self.array(data, len, 1, single, |b| i32::from(b[0] as i8))?),
            "FLOAT" => Data::Float(self.array(data, len, 4, single, f32_from)?),
            "FLOAT_VECTOR" => Data::Vector(self.array(data, len, 12, single, vector_from)?),
            "FLOAT4X4" => Data::Matrix(self.array(data, len, 64, single, |bytes| {
                Mat4::from_cols_array(&std::array::from_fn(|i| f32_from(&bytes[4*i..4*i+4])))
            })?),
            ty => bail!("unsupported baked attribute type {ty}"),
        })
    }

    fn attr(&mut self, item: &Json, len: usize, domain: Domain) -> Result<Attr> {
        let name = self.attr_name(label(item, "name")?);
        let storage = if item["storage_type"].as_str() == Some("SINGLE") {
            Storage::Single
        } else {
            Storage::Array
        };
        Ok(Attr {
            name,
            domain,
            data: self.attr_data(item, len)?,
            storage,
        })
    }

    fn read_attrs(
        &mut self,
        attrs: &mut Vec<Attr>,
        item: &Json,
        len: usize,
        domain: Domain,
    ) -> Result<()> {
        match label(item, "type")? {
            ty @ ("FLOAT_COLOR" | "BYTE_COLOR") => {
                let name = self.attr_name(label(item, "name")?);
                let single = item["storage_type"].as_str() == Some("SINGLE");
                let colors = if ty == "FLOAT_COLOR" {
                    self.array(&item["data"], len, 16, single, |b| {
                        [
                            f32_from(b),
                            f32_from(&b[4..]),
                            f32_from(&b[8..]),
                            f32_from(&b[12..]),
                        ]
                    })?
                } else {
                    self.array(&item["data"], len, 4, single, |b| {
                        std::array::from_fn(|i| {
                            let v = f32::from(b[i]) / 255.0;
                            if i == 3 {
                                v
                            } else if v < 0.04045 {
                                v / 12.92
                            } else {
                                ((v + 0.055) / 1.055).powf(2.4)
                            }
                        })
                    })?
                };
                let storage = if single {
                    Storage::Single
                } else {
                    Storage::Array
                };
                attrs.push(Attr {
                    name: format!(".ba_col_rgb.{name}"),
                    domain,
                    storage,
                    data: Data::Vector(colors.iter().map(|&[r, g, b, _]| [r, g, b]).collect()),
                });
                attrs.push(Attr {
                    name: format!(".ba_col_a.{name}"),
                    domain,
                    storage,
                    data: Data::Float(colors.into_iter().map(|c| c[3]).collect()),
                });
            }
            _ => attrs.push(self.attr(item, len, domain)?),
        }
        Ok(())
    }

    fn attr_name(&self, name: &str) -> String {
        match name.strip_prefix(".bake_") {
            Some(id) => format!(".anon.bake.{}.{}", self.prefix, id),
            None => name.to_owned(),
        }
    }

    fn materials(&self, component: &Json) -> Result<Vec<u64>> {
        let Some(materials) = component["materials"].as_array() else {
            return Ok(Vec::new());
        };
        ensure!(materials.len() <= 32767, "baked material count limit");
        materials
            .iter()
            .map(|item| {
                if item.is_null() {
                    return Ok(0);
                }
                let name = label(item, "name")?;
                ensure!(
                    item["lib_name"].as_str().is_none_or(str::is_empty),
                    "linked material in geometry bake"
                );
                self.file
                    .ids("MA")
                    .find(|v| v.id_name() == name)
                    .map(|v| v.old())
                    .with_context(|| format!("missing baked material {name}"))
            })
            .collect()
    }

    fn geometry(&mut self, data: &Json, depth: usize) -> Result<Option<Rc<Geo>>> {
        ensure!(depth < 64, "baked geometry nesting limit");
        let data = data.as_object().context("invalid baked geometry")?;
        if data.is_empty() {
            return Ok(None);
        }
        let mut instances = None;
        let mut components = Vec::new();
        for (kind, component) in data {
            if kind == "instances" {
                instances = Some(self.instances(component, depth + 1)?);
                continue;
            }
            let mut geo = Geo {
                complete: true,
                ..Geo::default()
            };
            if kind == "grease_pencil" {
                let layers = component["layers"]
                    .as_array()
                    .context("missing baked grease pencil layers")?;
                let n = layers.len();
                ensure!(n <= 32767, "baked grease pencil layer count limit");
                let opacities = self.array(&component["opacities"], n, 4, false, f32_from)?;
                let blend_modes =
                    self.array(&component["blend_modes"], n, 1, false, |b| b[0] as i8)?;
                let transforms = self.array(&component["transforms"], n, 64, false, matrix_from)?;
                geo.materials = self.materials(component)?;
                let mut rows = Vec::with_capacity(n);
                for (i, layer) in layers.iter().enumerate() {
                    let mut strokes =
                        self.geometry(&json!({"curves":&layer["strokes"]}), depth + 1)?;
                    if let Some(s) = &mut strokes {
                        if s.positions.is_empty() {
                            strokes = None;
                        } else {
                            Rc::make_mut(s).materials = geo.materials.clone();
                        }
                    }
                    rows.push(super::simzone_layers::Layer {
                        name: label(layer, "name")?.to_owned(),
                        opacity: opacities[i],
                        blend_mode: blend_modes[i],
                        transform: transforms[i],
                        strokes,
                        source: None,
                    });
                }
                let mut attrs = Vec::new();
                for item in component["layer_attributes"]
                    .as_array()
                    .context("missing baked grease pencil layer attributes")?
                {
                    self.read_attrs(&mut attrs, item, n, Domain::Point)?;
                }
                let order_3d = component["order_3d"].as_bool().unwrap_or_default();
                geo.layers = Some(Rc::new(Layers { rows, attrs, order_3d }));
                components.push(Rc::new(geo));
                continue;
            }
            if kind == "volume" {
                let generated = component.get("baku_grid");
                let block = generated.unwrap_or(&component["vdb"]);
                let size = usize::try_from(
                    block["size"]
                        .as_u64()
                        .context("missing OpenVDB archive size")?,
                )?;
                let bytes = self.blob(block, size)?;
                geo.volume = Some(if generated.is_some() {
                    let mut remaining = MAX_ELEMENTS;
                    gn_volume::VolumeComponent::Grids(gn_volume_codec::decode(&bytes,&mut remaining)?)
                } else {
                    ensure!(bytes.len() >= 8 && bytes.starts_with(b" BDV"),"invalid baked OpenVDB archive");
                    gn_volume::VolumeComponent::Archive { bytes:bytes.into(),source:None }
                });
                geo.materials = self.materials(component)?;
                components.push(Rc::new(geo));
                continue;
            }
            let (points, edges, faces, corners, curves) = match kind.as_str() {
                "mesh" => (
                    count(component, "num_vertices")?,
                    count(component, "num_edges")?,
                    count(component, "num_polygons")?,
                    count(component, "num_corners")?,
                    0,
                ),
                "curves" => (
                    count(component, "num_points")?,
                    0,
                    0,
                    0,
                    count(component, "num_curves")?,
                ),
                "pointcloud" => {
                    ensure!(
                        component["type"].as_i64().unwrap_or(0) == 0,
                        "unsupported baked point cloud type"
                    );
                    geo.cloud = true;
                    (count(component, "num_points")?, 0, 0, 0, 0)
                }
                feature => bail!("unsupported baked geometry component {feature}"),
            };
            if faces > 0 {
                geo.face_offsets =
                    self.array(&component["poly_offsets"], faces + 1, 4, false, i32_from)?.into();
                validate_offsets(&geo.face_offsets, corners)?;
            }
            if kind == "curves" {
                let offsets = if curves > 0 {
                    self.array(&component["curve_offsets"], curves + 1, 4, false, i32_from)?
                } else {
                    vec![0]
                };
                validate_offsets(&offsets, points)?;
                geo.curves = Some(mesh_nodes::CurveLayout {
                    ends: offsets.into_iter().skip(1).map(|v| v as usize).collect(),
                    cyclic: vec![false; curves],
                    ..Default::default()
                });
                if let Some(knots)=component.get("baku_custom_knots") {
                    let knots=knots.as_array().context("invalid baked custom NURBS knots")?;
                    ensure!(knots.len()<=curves,"invalid number of baked knot vectors");
                    let layout=geo.curves.as_mut().expect("curve component");
                    for row in knots {
                        let curve=count(row,"curve")?;
                        ensure!(curve<curves && !layout.knots.contains_key(&curve),"invalid baked knot spline index");
                        let num=count(row,"count")?;
                        let values=self.array(&row["data"],num,4,false,f32_from)?;
                        ensure!(values.iter().all(|v|v.is_finite()) && values.windows(2).all(|w|w[0]<=w[1]),
                            "invalid baked custom NURBS knots");
                        layout.knots.insert(curve,Rc::from(values));
                    }
                }
            }
            let attrs = component["attributes"]
                .as_array()
                .context("missing baked attributes")?;
            for attr in attrs {
                let name = label(attr, "name")?;
                let domain = label(attr, "domain")?;
                match name {
                    "position" => {
                        geo.positions = self.array(
                            &attr["data"],
                            points,
                            12,
                            attr["storage_type"].as_str() == Some("SINGLE"),
                            vector_from,
                        )?
                    }
                    ".edge_verts" => {
                        geo.edges = self.array(&attr["data"], edges, 8, false, |b| {
                            [i32_from(b), i32_from(&b[4..])]
                        })?.into();
                    }
                    ".corner_vert" => {
                        geo.corner_verts = self.array(&attr["data"], corners, 4, false, i32_from)?.into();
                    }
                    ".corner_edge" => {
                        geo.corner_edges = self.array(&attr["data"], corners, 4, false, i32_from)?.into();
                    }
                    "cyclic" if kind == "curves" => {
                        let Data::Bool(cyclic) = self.attr_data(attr, curves)? else {
                            bail!("invalid baked curve cyclic attribute");
                        };
                        geo.curves.as_mut().expect("curve component").cyclic = cyclic;
                    }
                    _ => {
                        let (domain, len) = match domain {
                            "POINT" => (Domain::Point, points),
                            "EDGE" => (Domain::Edge, edges),
                            "FACE" => (Domain::Face, faces),
                            "CURVE" if kind == "curves" => (Domain::Face, curves),
                            "CORNER" => (Domain::Corner, corners),
                            _ => bail!("unsupported baked attribute domain {domain}"),
                        };
                        self.read_attrs(&mut geo.attrs, attr, len, domain)?;
                    }
                }
            }
            ensure!(
                geo.positions.len() == points
                    && geo.edges.len() == edges
                    && geo.corner_verts.len() == corners
                    && geo.corner_edges.len() == corners,
                "missing baked topology attribute"
            );
            ensure!(
                geo.edges
                    .iter()
                    .flatten()
                    .chain(&geo.corner_verts)
                    .all(|&i| (i as usize) < points)
                    && geo.corner_edges.iter().all(|&i| (i as usize) < edges),
                "invalid bake topology index"
            );
            geo.materials = self.materials(component)?;
            components.push(Rc::new(geo));
        }
        simzone_components::combine(components, instances, self.remaining)
    }

    fn instances(&mut self, data: &Json, depth: usize) -> Result<mesh_nodes::Instances> {
        let len = count(data, "num_instances")?;
        let refs = data["references"]
            .as_array()
            .context("missing baked instance references")?;
        ensure!(refs.len() <= MAX_ELEMENTS, "baked reference limit");
        charge(self.remaining, refs.len())?;
        let references = refs
            .iter()
            .map(|g| self.geometry(g, depth))
            .collect::<Result<Vec<_>>>()?;
        let mut handles = Vec::new();
        let mut transforms = Vec::new();
        let mut attrs = Vec::new();
        for item in data["attributes"]
            .as_array()
            .context("missing baked instance attributes")?
        {
            match label(item, "name")? {
                ".reference_index" => {
                    let Data::Int(data) = self.attr_data(item, len)? else {
                        bail!("invalid baked instance handles");
                    };
                    handles = data;
                }
                "instance_transform" => {
                    transforms = self.array(
                        &item["data"],
                        len,
                        64,
                        item["storage_type"].as_str() == Some("SINGLE"),
                        matrix_from,
                    )?
                }
                _ => self.read_attrs(&mut attrs, item, len, Domain::Point)?,
            }
        }
        if handles.is_empty() && len > 0 {
            handles = self.array(&data["handles"], len, 4, false, i32_from)?;
        }
        if transforms.is_empty() && len > 0 {
            transforms = self.array(&data["transforms"], len, 64, false, matrix_from)?;
        }
        ensure!(
            handles.iter().all(|&i| (i as usize) < references.len()),
            "invalid baked instance handle"
        );
        Ok(mesh_nodes::Instances {
            references,
            handles,
            transforms,
            attrs,
        })
    }

    fn value(&mut self, value: &Json, depth: usize) -> Result<Value> {
        ensure!(depth < 64, "baked bundle nesting limit");
        let data = &value["data"];
        Ok(match label(value, "type")? {
            "FLOAT_COLOR" => Value::Color(json_vector(data)?),
            "FLOAT4X4" => Value::Matrix(Mat4::from_cols_array(&json_vector(data)?)),
            "BUNDLE" => {
                let items = value["items"].as_array().context("invalid baked bundle")?;
                charge(self.remaining, items.len())?;
                Value::Bundle(Rc::new(
                    items
                        .iter()
                        .map(|item| {
                            Ok((
                                label(item, "key")?.to_owned(),
                                label(item, "socket_idname")?.to_owned(),
                                self.value(&item["value"], depth + 1)?,
                            ))
                        })
                        .collect::<Result<_>>()?,
                ))
            }
            "GEOMETRY" => Value::Geo(self.geometry(data, 0)?),
            "FLOAT" => literal(Scalar::Float(json_float(data)?)),
            "FLOAT_VECTOR" => literal(Scalar::Vector(json_vector(data)?)),
            "INT" => literal(Scalar::Int(i32::try_from(
                data.as_i64().context("invalid baked int")?,
            )?)),
            "BOOLEAN" => literal(Scalar::Bool(
                data.as_bool().context("invalid baked boolean")?,
            )),
            "QUATERNION" => {
                let [w, x, y, z] = json_vector(data)?;
                Value::Rotation(Quat::from_xyzw(x, y, z, w))
            }
            "STRING" => Value::Text(if let Some(s) = data.as_str() {
                s.to_owned()
            } else {
                let n = count(data, "size")?;
                std::str::from_utf8(self.blob(data, n)?)?.to_owned()
            }),
            "ATTRIBUTE" => {
                if matches!(label(value, "data_type")?, "FLOAT_COLOR" | "BYTE_COLOR") {
                    return Ok(Value::Field(Rc::new(
                        super::simzone_values::color_attribute(
                            &self.attr_name(label(value, "name")?),
                        ),
                    )));
                }
                let kind = match label(value, "data_type")? {
                    "FLOAT" => Kind::Float,
                    "FLOAT_VECTOR" => Kind::Vector,
                    "FLOAT4X4" => Kind::Matrix,
                    "INT" => Kind::Int,
                    "BOOLEAN" => Kind::Bool,
                    ty => bail!("unsupported baked field type {ty}"),
                };
                Value::Field(Rc::new(Field::Attribute(
                    self.attr_name(label(value, "name")?),
                    kind,
                )))
            }
            ty => bail!("unsupported baked state value type {ty}"),
        })
    }
}

fn i32_from(b: &[u8]) -> i32 {
    i32::from_le_bytes(b[..4].try_into().expect("validated blob stride"))
}
fn f32_from(b: &[u8]) -> f32 {
    f32::from_bits(i32_from(b) as u32)
}
fn vector_from(b: &[u8]) -> [f32; 3] {
    [f32_from(b), f32_from(&b[4..]), f32_from(&b[8..])]
}
fn matrix_from(b: &[u8]) -> Mat4 {
    Mat4::from_cols_array(&std::array::from_fn(|i| f32_from(&b[4 * i..])))
}
fn json_float(v: &Json) -> Result<f32> {
    let value = v.as_f64().context("invalid baked float")? as f32;
    ensure!(value.is_finite(), "non-finite baked float");
    Ok(value)
}
fn json_vector<const N: usize>(v: &Json) -> Result<[f32; N]> {
    let arr = v
        .as_array()
        .filter(|a| a.len() == N)
        .context("invalid baked vector")?;
    let mut out = [0.0; N];
    for (v, dst) in arr.iter().zip(&mut out) {
        *dst = json_float(v)?;
    }
    Ok(out)
}
fn validate_offsets(offsets: &[i32], end: usize) -> Result<()> {
    ensure!(
        offsets.first() == Some(&0)
            && offsets.last().is_some_and(|&i| i as usize == end)
            && offsets.windows(2).all(|p| p[0] < p[1]),
        "invalid baked offsets"
    );
    Ok(())
}

fn decode(
    file: &Blend<'_>,
    meta: &[u8],
    load: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
    prefix: String,
    remaining: &mut usize,
) -> Result<Rc<Values>> {
    ensure!(meta.len() <= MAX_META_BYTES, "bake metadata size limit");
    let root: Json = serde_json::from_slice(meta).context("reading Blender bake metadata")?;
    ensure!(
        root["version"].as_i64() == Some(3),
        "unsupported Blender bake version"
    );
    let items = root["items"].as_object().context("missing baked items")?;
    charge(remaining, items.len())?;
    let mut reader = Reader {
        file,
        load,
        loaded: HashMap::new(),
        used: 0,
        remaining,
        prefix,
    };
    let values = items
        .iter()
        .map(|(key, value)| {
            let id: i32 = key
                .parse()
                .context("invalid baked socket item identifier")?;
            Ok((format!("Item_{id}"), reader.value(value, 0)?))
        })
        .collect::<Result<Values>>()?;
    Ok(Rc::new(values))
}

fn packed_file<'a>(row: ba_blend::Value<'a>, limit: usize) -> Result<&'a [u8]> {
    let packed = row
        .follow("packed_file")
        .context("missing packed bake data")?;
    let size = usize::try_from(packed.int("size")).context("invalid packed bake file size")?;
    ensure!(size <= limit, "packed bake file size limit");
    packed
        .data("data")
        .and_then(|b| b.get(..size))
        .context("truncated packed bake file")
}

fn file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', '\0'])
}

pub(super) fn frame_name(name: &str) -> Option<f32> {
    name.strip_suffix(".json")?
        .replace('_', ".")
        .parse::<f32>()
        .ok()
        .filter(|f| f.is_finite())
}

pub(super) fn packed_sample(
    file: &Blend<'_>,
    packed: ba_blend::Value<'_>,
    frame: f32,
    still: bool,
    bake: bool,
    prefix: String,
    remaining: &mut usize,
) -> Result<Option<Rc<Values>>> {
    let count = |name| -> Result<usize> {
        let n = usize::try_from(packed.int(name)).context("invalid packed bake file count")?;
        ensure!(n <= MAX_FILES, "packed bake file count limit");
        Ok(n)
    };
    let metas = count("meta_files_num")?;
    let blobs = count("blob_files_num")?;
    let mut samples = Samples::default();
    for row in packed.array("meta_files").take(metas) {
        if let Some(f) = frame_name(row.string("name")) {
            samples.add(f, frame, still, row);
        }
    }
    let mut load = |name: &str| {
        let row = packed
            .array("blob_files")
            .take(blobs)
            .find(|row| row.string("name") == name)
            .with_context(|| format!("missing packed bake blob {name}"))?;
        Ok(packed_file(row, MAX_BLOB_BYTES)?.to_vec())
    };
    samples.read(frame, bake, remaining, |row, budget| {
        decode(
            file,
            packed_file(row, MAX_META_BYTES)?,
            &mut load,
            prefix.clone(),
            budget,
        )
    })
}

fn read_limited(path: &std::path::Path, size: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let path = crate::blend_bridge::external_path(path)?;
    let info = std::fs::symlink_metadata(path.as_ref())?;
    ensure!(
        info.is_file() && info.len() <= size as u64,
        "invalid Blender bake file {}",
        path.display()
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path.as_ref())?
        .take(size as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= size, "Blender bake size limit");
    Ok(bytes)
}

pub(super) fn disk_sample(
    file: &Blend<'_>,
    root: &std::path::Path,
    frame: f32,
    still: bool,
    bake: bool,
    prefix: String,
    remaining: &mut usize,
) -> Result<Option<Rc<Values>>> {
    let dir = root.join("meta");
    let iter = match crate::blend_bridge::external_read_dir(&dir) {
        Ok(iter) => iter,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut samples = Samples::default();
    for (i, entry) in iter.enumerate() {
        ensure!(i < MAX_FILES, "disk bake file count limit");
        let entry = entry?;
        if let Some(f) = entry.file_name().to_str().and_then(frame_name) {
            samples.add(f, frame, still, entry.path());
        }
    }
    let blobs = root.join("blobs");
    let mut load = |name: &str| read_limited(&blobs.join(name), MAX_BLOB_BYTES);
    samples.read(frame, bake, remaining, |meta, budget| {
        decode(
            file,
            &read_limited(&meta, MAX_META_BYTES)?,
            &mut load,
            prefix.clone(),
            budget,
        )
    })
}

struct Samples<T> {
    previous: Option<(f32, T)>,
    next: Option<(f32, T)>,
}

impl<T> Default for Samples<T> {
    fn default() -> Self {
        Self {
            previous: None,
            next: None,
        }
    }
}

impl<T> Samples<T> {
    fn add(&mut self, time: f32, frame: f32, still: bool, value: T) {
        if (still || time <= frame) && self.previous.as_ref().is_none_or(|(f, _)| time > *f) {
            self.previous = Some((time, value));
        } else if !still && time > frame && self.next.as_ref().is_none_or(|(f, _)| time < *f) {
            self.next = Some((time, value));
        }
    }

    fn read(
        self,
        frame: f32,
        bake: bool,
        remaining: &mut usize,
        mut load: impl FnMut(T, &mut usize) -> Result<Rc<Values>>,
    ) -> Result<Option<Rc<Values>>> {
        let Some((time, prev)) = self.previous else {
            return if bake {
                self.next.map(|(_, row)| load(row, remaining)).transpose()
            } else {
                Ok(None)
            };
        };
        let prev = load(prev, remaining)?;
        if let Some((new_time, next)) = self.next.filter(|_| time < frame) {
            let next = load(next, remaining)?;
            return mix::values(prev, &next, (frame - time) / (new_time - time), remaining)
                .map(Some);
        }
        Ok(Some(prev))
    }
}
