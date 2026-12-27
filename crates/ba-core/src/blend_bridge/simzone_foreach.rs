//! Execute a For Each Element body in a fresh interpreter scope per element.
//! Body requests are lazy, using the same explicit socket stack as Repeat.
use super::*;

pub(super) struct ElementLoop {
    source: Rc<Geo>,
    components: Vec<ElementComponent>,
    at_component: usize,
    at_element: usize,
    body: Option<Rc<Frame>>,
    values: HashMap<String, Value>,
    generated: HashMap<String, Vec<Rc<Geo>>>,
    main: HashMap<String, Vec<Data>>,
    result: Option<Rc<Geo>>,
    complete: bool,
}

struct ElementComponent {
    geo: Rc<Geo>,
    evaluation: Rc<Geo>,
    indices: Vec<usize>,
    inputs: Vec<(String, Rc<Data>)>,
}

pub(super) fn element_value(data: &Data, index: usize) -> Value {
    match data {
        Data::Bool(v) => literal(Scalar::Bool(v[index])),
        Data::Int(v) => literal(Scalar::Int(v[index])),
        Data::Float(v) => literal(Scalar::Float(v[index])),
        Data::Vector(v) => literal(Scalar::Vector(v[index])),
        Data::Matrix(v) => Value::Matrix(v[index]),
    }
}
pub(super) fn assign(data: &mut Data, index: usize, value: Scalar) -> Result<()> {
    match (data, value) {
        (Data::Bool(v), Scalar::Bool(a)) => v[index] = a,
        (Data::Int(v), Scalar::Int(a)) => v[index] = a,
        (Data::Float(v), Scalar::Float(a)) => v[index] = a,
        (Data::Vector(v), Scalar::Vector(a)) => v[index] = a,
        _ => bail!("foreach value type mismatch"),
    }
    Ok(())
}

fn element(geo: &Rc<Geo>, domain: Domain, index: usize, budget: &mut usize) -> Result<Value> {
    if let Some(layers) = &geo.layers {
        return Ok(Value::Geo(Some(layers.element(index))));
    }
    if let Some(instances) = &geo.instances {
        let attrs = instances
            .attrs
            .iter()
            .map(|a| mesh_nodes::Attr {
                data: a.data.gather(&[index]),
                ..a.clone()
            })
            .collect();
        return Ok(Value::Geo(Some(Rc::new(Geo {
            instances: Some(mesh_nodes::Instances {
                handles: vec![0],
                references: vec![instances.references[instances.handles[index] as usize].clone()],
                transforms: vec![instances.transforms[index]],
                attrs,
            }),
            complete: true,
            ..Geo::default()
        }))));
    }
    if domain == Domain::Corner {
        return Ok(Value::Geo(None));
    }
    if geo.curves.is_some() {
        if domain == Domain::Face {
            return Ok(Value::Geo(Some(Rc::new(simzone_splines::element(
                geo, index, budget,
            )?))));
        }
        ensure!(domain == Domain::Point, "unsupported foreach curve domain");
        let mut point = gn_curves::poly(vec![geo.positions[index]], false);
        for attr in geo.attrs.iter().filter(|a| a.domain == Domain::Point) {
            point.set_attr(
                &attr.name,
                Domain::Point,
                attr.data.gather(&[index]),
                attr.storage,
            );
        }
        return Ok(Value::Geo(Some(Rc::new(point))));
    }
    charge(budget, geo.domain_size(domain))?;
    let mut keep = vec![false; geo.domain_size(domain)];
    keep[index] = true;
    Ok(Value::Geo(
        match geo.copy_selection(&keep, domain, budget)? {
            mesh_nodes::Kept::Part(part) => Some(Rc::new(*part)),
            mesh_nodes::Kept::Everything => Some(geo.clone()),
            mesh_nodes::Kept::Nothing => None,
        },
    ))
}

fn anon(frame: &Rc<Frame>, node: &Node, id: &str) -> String {
    format!(".anon.foreach.{}.{:x}.{id}", frame.id, node.old)
}

fn propagate(
    mut geo: Rc<Geo>,
    source: &Geo,
    source_domain: Domain,
    index: usize,
    budget: &mut usize,
) -> Result<Rc<Geo>> {
    if source.attrs.is_empty() {
        return Ok(geo);
    }
    let g = Rc::make_mut(&mut geo);
    let dst_domain = if g.curves.is_some() {
        Domain::Face
    } else {
        Domain::Point
    };
    for attr in &source.attrs {
        if matches!(
            attr.name.as_str(),
            "position"
                | "id"
                | "radius"
                | "material_index"
                | "curve_type"
                | "resolution"
                | "knots_mode"
                | "cyclic"
                | "nurbs_order"
                | "nurbs_weight"
                | "handle_left"
                | "handle_right"
                | "handle_type_left"
                | "handle_type_right"
        ) {
            continue;
        }
        let values = if attr.domain == source_domain {
            attr.data.gather(&[index])
        } else {
            source.read_attr(attr, source_domain)?.0.gather(&[index])
        };
        let count = g.domain_size(dst_domain);
        if count != 0 && g.attr(&attr.name).is_none() {
            charge(budget, count)?;
            g.set_attr(
                &attr.name,
                dst_domain,
                values.gather(&vec![0; count]),
                Storage::Single,
            );
        }
        if let Some(layers) = &mut g.layers
            && !layers.attrs.iter().any(|a| a.name == attr.name)
        {
            let n = layers.rows.len();
            charge(budget, n)?;
            Rc::make_mut(layers).set(&attr.name, values.gather(&vec![0; n]), Storage::Single);
        }
        if let Some(instances) = &mut g.instances
            && !instances.attrs.iter().any(|a| a.name == attr.name)
        {
            let n = instances.handles.len();
            charge(budget, n)?;
            instances.attrs.push(mesh_nodes::Attr {
                name: attr.name.clone(),
                domain: Domain::Point,
                data: values.gather(&vec![0; n]),
                storage: Storage::Single,
            });
        }
    }
    for part in &mut g.components {
        *part = propagate(part.clone(), source, source_domain, index, budget)?;
    }
    Ok(geo)
}

impl Interp<'_, '_> {
    pub(super) fn store_extended_attribute(
        &mut self,
        frame: &Rc<Frame>,
        index: usize,
        geo: &Rc<Geo>,
        kind: Kind,
        domain: i64,
    ) -> Result<Value> {
        let name = self.text(frame, index, "Name")?;
        if !procedural_attribute_name(&name) || matches!(name.as_str(),
            "position" | "material_index" | "sharp_face" | "sharp_edge" | "custom_normal")
        {
            return Ok(Value::Geo(Some(geo.clone())));
        }
        let mask = self.field(frame, index, &["Selection"])?;
        let value = convert(self.field(frame, index, &["Value"])?, kind);
        self.store_extended_columns(geo, domain, &mask, &[(name, value)])
    }

    pub(super) fn store_extended_columns(
        &mut self, geo: &Rc<Geo>, domain: i64, mask: &Rc<Field>, columns: &[(String, Rc<Field>)],
    ) -> Result<Value> {
        let component = match domain {
            4 => simzone_components::Component::Curves,
            6 => simzone_components::Component::Layers,
            _ => simzone_components::Component::Mesh,
        };
        let (evaluation, inner_domain) = match domain {
            5 => {
                let Some(instances) = &geo.instances else {
                    return Ok(Value::Geo(Some(geo.clone())));
                };
                (
                    Rc::new(simzone_realize::instance_proxy(instances)),
                    Domain::Point,
                )
            }
            4 | 6 => {
                let Some(source) =
                    simzone_components::select_component(geo, component, self.remaining)?
                else {
                    return Ok(Value::Geo(Some(geo.clone())));
                };
                if domain == 6 {
                    (
                        source.layers.as_ref().expect("layer component").proxy(),
                        Domain::Point,
                    )
                } else {
                    (source, Domain::Face)
                }
            }
            _ => bail!("invalid extended attribute domain"),
        };
        let mut out = self.copy(geo)?;
        let mut fields =
            FieldEval::shared(&evaluation, inner_domain, self.remaining, &mut self.normals);
        let selected = fields.bools(mask)?;
        let partial = selected.contains(&false);
        for (name, value) in columns {
            let values = fields.eval(value)?;
            let kind = values.kind();
            let data = if partial {
                let old = if let Some(attr) = evaluation.attr(name) {
                    evaluation.read_attr(attr, inner_domain)?.0.convert(kind)
                } else { Data::zeros(kind, selected.len()) };
                select(&selected, &values, &old)
            } else { Rc::unwrap_or_clone(values) };
            if domain == 5 {
                let attrs = &mut out.instances.as_mut().expect("instance component").attrs;
                mesh_nodes::remove_shadowed_columns(attrs, name);
                if let Some(old) = attrs.iter_mut().find(|a| a.name == *name) {
                    old.data = data;
                    old.storage = Storage::Array;
                } else {
                    attrs.push(mesh_nodes::Attr {
                        name: name.clone(),
                        domain: Domain::Point,
                        data,
                        storage: Storage::Array,
                    });
                }
            } else {
                let out = if simzone_components::kind(&out) == component {
                    &mut out
                } else {
                    Rc::make_mut(out.components.iter_mut()
                        .find(|g| simzone_components::kind(g) == component)
                        .expect("extended domain component"))
                };
                if let Some(layers) = &mut out.layers {
                    Rc::make_mut(layers).set(name, data, Storage::Array);
                } else {
                    out.clear_shadowed_attributes(name);
                    out.set_attr(name, inner_domain, data, Storage::Array);
                }
            }
        }
        Ok(Value::Geo(Some(Rc::new(out))))
    }

    pub(super) fn capture_foreach_domain(
        &mut self,
        geo: &Rc<Geo>,
        domain: i64,
        field: &Rc<Field>,
        name: &str,
    ) -> Result<Rc<Geo>> {
        if domain == 5 {
            let Some(instances) = &geo.instances else {
                return Ok(geo.clone());
            };
            let proxy = Rc::new(simzone_realize::instance_proxy(instances));
            let data = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals)
                .eval(field)?;
            let mut out = self.copy(geo)?;
            out.instances
                .as_mut()
                .expect("instance component")
                .attrs
                .push(mesh_nodes::Attr {
                    name: name.to_owned(),
                    domain: Domain::Point,
                    storage: Storage::Array,
                    data: Rc::unwrap_or_clone(data),
                });
            return Ok(Rc::new(out));
        }
        if domain == 4 {
            let mut out = self.copy(geo)?;
            if out.curves.is_some() {
                let data = FieldEval::shared(geo, Domain::Face, self.remaining, &mut self.normals)
                    .eval(field)?;
                out.set_attr(
                    name,
                    Domain::Face,
                    Rc::unwrap_or_clone(data),
                    Storage::Array,
                );
            }
            for part in &mut out.components {
                if part.curves.is_some() {
                    *part = self.capture_foreach_domain(part, domain, field, name)?;
                }
            }
            return Ok(Rc::new(out));
        }
        if domain == 6 {
            let Some(part) = simzone_components::select_component(
                geo,
                simzone_components::Component::Layers,
                self.remaining,
            )?
            else {
                return Ok(geo.clone());
            };
            let layers = part.layers.as_ref().expect("layer component");
            let proxy = layers.proxy();
            let data = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals)
                .eval(field)?;
            let mut out = self.copy(geo)?;
            let target = if out.layers.is_some() {
                &mut out
            } else {
                Rc::make_mut(
                    out.components
                        .iter_mut()
                        .find(|g| g.layers.is_some())
                        .expect("layer component"),
                )
            };
            Rc::make_mut(target.layers.as_mut().expect("layer component")).set(
                name,
                Rc::unwrap_or_clone(data),
                Storage::Array,
            );
            return Ok(Rc::new(out));
        }
        self.capture_component_field(geo, attribute_domain(domain)?, field, name)
    }
    fn foreach_prepare(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Option<(usize,Domain,i64)>> {
        let node = &frame.tree.nodes[index];
        let input = frame
            .tree
            .nodes
            .iter()
            .position(|n| {
                n.idname == "GeometryNodeForeachGeometryElementInput"
                    && self
                        .storage_int(
                            n,
                            "NodeGeometryForeachGeometryElementInput",
                            "output_node_id",
                        )
                        .ok()
                        == Some(i64::from(node.identifier))
            })
            .context("unpaired foreach output")?;
        let raw_domain =
            self.storage_int(node, "NodeGeometryForeachGeometryElementOutput", "domain")?;
        let domain = match raw_domain {
            4 => Domain::Face,
            5 | 6 => Domain::Point,
            _ => attribute_domain(raw_domain)?,
        };
        let key = (frame.id, input);
        if !self.foreach.contains_key(&key) {
            let Some(source) = self.geo(frame, input, &["Geometry"])? else { return Ok(None); };
            let input_node = &frame.tree.nodes[input];
            let selection = self.field(frame, input, &["Selection"])?;
            let fields = input_node
                .inputs
                .iter()
                .filter(|s| s.identifier.starts_with("Input_"))
                .map(|socket| {
                    let Value::Field(field) = self.input(frame, input, socket)? else {
                        bail!("unsupported foreach input field");
                    };
                    Ok((socket.identifier.clone(), field))
                })
                .collect::<Result<Vec<_>>>()?;
            let mut geometry = Vec::new();
            if raw_domain == 6 {
                if let Some(geo) = simzone_components::select_component(
                    &source,
                    simzone_components::Component::Layers,
                    self.remaining,
                )? {
                    let evaluation = geo.layers.as_ref().expect("layer component").proxy();
                    geometry.push((geo, evaluation));
                }
            } else if raw_domain == 5 {
                if let Some(instances) = &source.instances {
                    charge(self.remaining, instances.handles.len())?;
                    let evaluation = Rc::new(simzone_realize::instance_proxy(instances));
                    geometry.push((source.clone(), evaluation));
                }
            } else {
                let kinds: &[_] = match raw_domain {
                    0 => &[
                        simzone_components::Component::Mesh,
                        simzone_components::Component::Points,
                        simzone_components::Component::Curves,
                    ],
                    1..=3 => &[simzone_components::Component::Mesh],
                    4 => &[simzone_components::Component::Curves],
                    _ => bail!("unsupported foreach layer source"),
                };
                for &k in kinds {
                    if let Some(geo) =
                        simzone_components::select_component(&source, k, self.remaining)?
                    {
                        geometry.push((geo.clone(), geo));
                    }
                }
            }
            let mut components = Vec::new();
            for (geo, evaluation) in geometry {
                let mut eval =
                    FieldEval::shared(&evaluation, domain, self.remaining, &mut self.normals);
                let indices = eval
                    .bools(&selection)?
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &keep)| keep.then_some(i))
                    .collect();
                let inputs = fields
                    .iter()
                    .map(|(id, f)| Ok((id.clone(), eval.eval(f)?)))
                    .collect::<Result<_>>()?;
                drop(eval);
                components.push(ElementComponent {
                    geo,
                    evaluation,
                    indices,
                    inputs,
                });
            }
            let mut main = HashMap::new();
            for socket in node
                .inputs
                .iter()
                .filter(|s| s.identifier.starts_with("Main_"))
            {
                let kind = socket_kind(socket).context("unsupported foreach main item type")?;
                let mut fields = Vec::new();
                for component in &components {
                    let n = component.evaluation.domain_size(domain);
                    charge(self.remaining, n)?;
                    fields.push(Data::zeros(kind, n));
                }
                main.insert(socket.identifier.clone(), fields);
            }
            self.foreach.insert(
                key,
                ElementLoop {
                    source,
                    components,
                    at_component: 0,
                    at_element: 0,
                    body: None,
                    values: HashMap::new(),
                    generated: HashMap::new(),
                    main,
                    result: None,
                    complete: false,
                },
            );
        }
        Ok(Some((input,domain,raw_domain)))
    }

    fn foreach_body(&mut self, frame: &Rc<Frame>, input: usize, domain: Domain, point: usize, wants_element: bool) -> Result<Rc<Frame>> {
        let state = self.foreach.get_mut(&(frame.id,input)).expect("foreach state");
        if let Some(body) = &state.body { return Ok(body.clone()); }
        let source = &state.components[state.at_component];
        charge(self.remaining,1)?;
        self.frame_count += 1;
        let mut values = HashMap::from([("Index".into(),literal(Scalar::Int(point as i32)))]);
        if wants_element {
            values.insert("Element".into(),element(&source.geo,domain,point,self.remaining)?);
        }
        for (id,data) in &source.inputs { values.insert(id.clone(),element_value(data,point)); }
        let body = Rc::new(Frame { id:self.frame_count,depth:frame.depth,tree:frame.tree.clone(),
            parent:frame.parent.clone(),repeat:Some((frame.clone(),input)),closure:frame.closure.clone() });
        state.values = values;
        state.body = Some(body.clone());
        Ok(body)
    }

    pub(super) fn foreach_viewer_frame(&mut self, frame: &Rc<Frame>, index: usize, mut inspection: usize) -> Result<Rc<Frame>> {
        let (input,domain,_) = self.foreach_prepare(frame,index)?.context("Viewer foreach zone has no geometry")?;
        let state = self.foreach.get_mut(&(frame.id,input)).expect("foreach state");
        for (component,source) in state.components.iter().enumerate() {
            if let Some(&point) = source.indices.get(inspection) {
                state.at_component = component;
                state.at_element = inspection;
                state.body = None;
                return self.foreach_body(frame,input,domain,point,true);
            }
            inspection -= source.indices.len();
        }
        anyhow::bail!("Viewer foreach inspection index is outside the zone")
    }

    pub(super) fn foreach_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        if node.idname == "GeometryNodeForeachGeometryElementInput" {
            let mut scope = frame;
            while let Some((parent, input)) = &scope.repeat {
                if *input == index {
                    return self.foreach.get(&(parent.id,index)).and_then(|state| state.values.get(&out.identifier))
                        .cloned().context("missing foreach input value");
                }
                scope = parent;
            }
            bail!("foreach input used outside its zone");
        }
        if out.identifier.starts_with("Main_") || !is_geometry(out) && out.identifier.starts_with("Generation_") {
            let kind = socket_kind(out).context("unsupported foreach attribute socket")?;
            return Ok(Value::Field(Rc::new(Field::Attribute(anon(frame,node,&out.identifier),kind))));
        }
        let Some((input,domain,raw_domain)) = self.foreach_prepare(frame,index)? else { return Ok(Value::Geo(None)); };
        let key = (frame.id,input);
        let wants_element = frame.tree.nodes[input]
            .outputs
            .iter()
            .find(|s| s.identifier == "Element")
            .is_some_and(|socket| {
                frame
                    .tree
                    .links_to
                    .values()
                    .flatten()
                    .any(|l| l.from_socket == socket.old)
            });
        let fields = node
            .inputs
            .iter()
            .filter(|s| {
                s.identifier.starts_with("Main_") || s.identifier.starts_with("Generation_")
            })
            .collect::<Vec<_>>();
        while !self.foreach[&key].complete {
            let state = self.foreach.get_mut(&key).expect("foreach state");
            let Some(src) = state.components.get(state.at_component) else {
                break;
            };
            let Some(&which) = src.indices.get(state.at_element) else {
                state.at_component += 1;
                state.at_element = 0;
                continue;
            };
            let body = self.foreach_body(frame,input,domain,which,wants_element)?;
            let outputs = fields
                .iter()
                .map(|s| self.input(&body, index, s))
                .collect::<Result<Vec<_>>>()?;
            let mut generated = Vec::<(String, Option<Rc<Geo>>)>::new();
            let component = self.foreach[&key].at_component;
            for (s, value) in fields.iter().zip(outputs) {
                match value {
                    Value::Field(f) if s.identifier.starts_with("Main_") => {
                        if f.kind() == Kind::Matrix {
                            let matrix = self.constant_matrix(&f)?;
                            let Data::Matrix(data) = &mut self.foreach.get_mut(&key).expect("foreach state")
                                .main.get_mut(&s.identifier).context("missing foreach main item")?[component]
                            else { bail!("foreach matrix type mismatch") };
                            data[which] = matrix;
                            continue;
                        }
                        let value = self.constant(&f)?;
                        let data = &mut self
                            .foreach
                            .get_mut(&key)
                            .expect("foreach state")
                            .main
                            .get_mut(&s.identifier)
                            .context("missing foreach main item")?[component];
                        assign(data, which, value)?;
                    }
                    Value::Geo(geo) if s.identifier.starts_with("Generation_") => {
                        generated.push((s.identifier.clone(), geo))
                    }
                    Value::Field(f) if s.identifier.starts_with("Generation_") => {
                        let Some((_, Some(geo))) = generated.last_mut() else {
                            continue;
                        };
                        let raw = self.file.get(node.old).and_then(|n| n.follow("storage"));
                        let id = s
                            .identifier
                            .strip_prefix("Generation_")
                            .and_then(|s| s.parse::<i64>().ok());
                        let attr_domain = raw
                            .and_then(|v| {
                                v.array("generation_items.items")
                                    .take(v.int("generation_items.items_num").clamp(0, 100_000)
                                        as usize)
                                    .find(|i| Some(i.int("identifier")) == id)
                            })
                            .map_or(0, |i| i.int("domain"));
                        let name = anon(frame, node, &s.identifier);
                        *geo = self.capture_foreach_domain(geo, attr_domain, &f, &name)?;
                    }
                    _ => bail!("unsupported foreach result socket {}", s.identifier),
                }
            }
            let state = self.foreach.get_mut(&key).expect("foreach state");
            for (id, geo) in generated {
                if let Some(geo) = geo {
                    let src = &state.components[component];
                    let geo = propagate(geo, &src.evaluation, domain, which, self.remaining)?;
                    state.generated.entry(id).or_default().push(geo);
                }
            }
            state.at_element += 1;
            state.body = None;
        }
        let state = self.foreach.get_mut(&key).expect("foreach state");
        if !state.complete {
            if state.main.is_empty() {
                state.result = Some(state.source.clone());
            } else {
                let mut result = (*state.source).clone();
                charge(self.remaining, result.size())?;
                for (i, src) in state.components.iter().enumerate() {
                    if raw_domain == 5 {
                        let instances = result.instances.as_mut().expect("foreach instances");
                        for (id, data) in &state.main {
                            instances.attrs.push(mesh_nodes::Attr {
                                name: anon(frame, node, id),
                                domain: Domain::Point,
                                data: data[i].clone(),
                                storage: Storage::Array,
                            });
                        }
                    } else {
                        let kind = simzone_components::kind(&src.geo);
                        let dst = if simzone_components::has_component(&result)
                            && simzone_components::kind(&result) == kind
                        {
                            &mut result
                        } else {
                            Rc::make_mut(
                                result
                                    .components
                                    .iter_mut()
                                    .find(|g| simzone_components::kind(g) == kind)
                                    .context("missing foreach component")?,
                            )
                        };
                        for (id, data) in &state.main {
                            let name = anon(frame, node, id);
                            if let Some(layers) = &mut dst.layers {
                                Rc::make_mut(layers).set(&name, data[i].clone(), Storage::Array);
                            } else {
                                dst.set_attr(&name, domain, data[i].clone(), Storage::Array);
                            }
                        }
                    }
                }
                state.result = Some(Rc::new(result));
            }
            state.complete = true;
        }
        if out.identifier == "Geometry" {
            return Ok(Value::Geo(state.result.clone()));
        }
        let removed = state.generated.remove(&out.identifier);
        let value = match removed {
            Some(parts) => Value::Geo(simzone_components::join_parts(&parts, self.remaining)?),
            None => Value::Geo(None),
        };
        Ok(value)
    }
}
