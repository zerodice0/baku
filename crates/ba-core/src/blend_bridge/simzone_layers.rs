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
    pub source: Option<(u64,u64,u64,usize)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::blend_bridge) struct Layers {
    pub rows: Vec<Layer>,
    pub attrs: Vec<Attr>,
    pub order_3d: bool,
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
                order_3d: self.order_3d,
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

#[derive(Clone, Copy)]
enum LayerOperation<'a> {
    Depth(bool),
    Merge { selection: &'a Rc<Field>, group_id: Option<&'a Rc<Field>> },
}

impl Interp<'_, '_> {
    pub(super) fn grease_layer_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let Some(mut geo) = self.geo(frame, index, &["Grease Pencil"])? else { return Ok(Value::Geo(None)); };
        let selection;
        let group_id;
        let operation = if frame.tree.nodes[index].idname == "GeometryNodeSetGreasePencilDepth" {
            LayerOperation::Depth(self.int_input(frame, index, "Depth Order")? == 4)
        } else {
            selection = self.field(frame, index, &["Selection"])?;
            group_id = if self.int_input(frame, index, "Mode")? == 1 {
                Some(self.field(frame, index, &["Group ID"])?)
            } else { None };
            LayerOperation::Merge { selection: &selection, group_id: group_id.as_ref() }
        };
        self.edit_layer_geometry(&mut geo, operation, &mut HashMap::new(), 0)?;
        Ok(Value::Geo(Some(geo)))
    }

    fn edit_layer_geometry(
        &mut self, geo: &mut Rc<Geo>, operation: LayerOperation<'_>,
        cache: &mut HashMap<*const Geo, (Rc<Geo>, Rc<Geo>)>, depth: usize,
    ) -> Result<()> {
        ensure!(depth < 64, "Grease Pencil layer nesting limit");
        if geo.layers.is_none() && geo.components.is_empty() && geo.instances.is_none() { return Ok(()); }
        let key = Rc::as_ptr(geo);
        if let Some((_, result)) = cache.get(&key) { *geo = result.clone(); return Ok(()); }
        let layers = if let Some(layers) = &geo.layers {
            match operation {
                LayerOperation::Depth(order_3d) if layers.order_3d != order_3d => {
                    charge(self.remaining, layers.rows.len())?;
                    Some(Rc::new(Layers { order_3d, ..layers.as_ref().clone() }))
                }
                LayerOperation::Depth(_) => None,
                LayerOperation::Merge { selection, group_id } => self.merge_layers(layers, selection, group_id)?.map(Rc::new),
            }
        } else { None };
        if layers.is_none() && geo.components.is_empty() && geo.instances.is_none() { return Ok(()); }
        let original = geo.clone();
        charge(self.remaining, geo.size())?;
        let edited = Rc::make_mut(geo);
        if layers.is_some() { edited.layers = layers; }
        for part in &mut edited.components {
            self.edit_layer_geometry(part, operation, cache, depth + 1)?;
        }
        if let Some(instances) = &mut edited.instances {
            for reference in instances.references.iter_mut().flatten() {
                self.edit_layer_geometry(reference, operation, cache, depth + 1)?;
            }
        }
        cache.insert(key, (original, geo.clone()));
        Ok(())
    }

    fn merge_layers(&mut self, layers: &Layers, selection: &Rc<Field>, group_id: Option<&Rc<Field>>) -> Result<Option<Layers>> {
        if layers.rows.is_empty() { return Ok(None); }
        let proxy = layers.proxy();
        let mut eval = FieldEval::shared(&proxy, Domain::Point, self.remaining, &mut self.normals);
        let selected = eval.eval(selection)?;
        let group_ids = group_id.map(|field| eval.eval(field)).transpose()?;
        let selected = bools(&selected)?;
        let group_ids = group_ids.as_deref().map(|values| match values {
            Data::Int(values) => Ok(values.as_slice()),
            _ => bail!("expected integer group ID"),
        }).transpose()?;
        drop(eval);
        let mut by_id = HashMap::new();
        let mut by_name = HashMap::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for (index, row) in layers.rows.iter().enumerate() {
            let next = groups.len();
            let group = if !selected[index] { next } else if let Some(ids) = group_ids {
                *by_id.entry(ids[index]).or_insert(next)
            } else {
                *by_name.entry(row.name.as_str()).or_insert(next)
            };
            if group == next { groups.push(Vec::new()); }
            groups[group].push(index);
        }
        if group_ids.is_some() && groups.len() == layers.rows.len() { return Ok(None); }
        charge(self.remaining, groups.len().saturating_mul(layers.attrs.len().saturating_add(1)))?;
        let mut result = Layers { rows: Vec::with_capacity(groups.len()), attrs: Vec::with_capacity(layers.attrs.len()),
            order_3d: layers.order_3d };
        for indices in &groups {
            let first = &layers.rows[indices[0]];
            let strokes = if indices.len() == 1 { first.strokes.clone() } else {
                let inverse = first.transform.inverse();
                let mut drawings = Vec::new();
                for &i in indices {
                    let row = &layers.rows[i];
                    let Some(strokes) = row.strokes.as_ref().filter(|s| !s.positions.is_empty()) else { continue };
                    drawings.push(if row.transform == first.transform { strokes.clone() } else {
                        Rc::new(simzone_components::transform_geometry(strokes, inverse * row.transform, self.remaining)?)
                    });
                }
                simzone_components::join_parts(&drawings, self.remaining)?
            };
            result.rows.push(Layer {
                name: first.name.clone(), opacity: first.opacity, blend_mode: 0,
                transform: first.transform, source: None, strokes: Some(strokes.unwrap_or_else(|| {
                    Rc::new(Geo { curves: Some(mesh_nodes::CurveLayout::default()), complete: true, ..Geo::default() })
                })),
            });
        }
        for attr in &layers.attrs {
            let data = attr.data.mix_indices(groups.len(), |i| groups[i].as_slice());
            result.set(&attr.name, data, Storage::Array);
        }
        Ok(Some(result))
    }

    pub(super) fn grease_attribute_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let fill = named(out, "Fill");
        let (attr, kind) = match node.idname.as_str() {
            "GeometryNodeGreasePencilColor" => {
                let attr = if fill { "fill_color" } else { "vertex_color" };
                return Ok(Value::Field(Rc::new(simzone_values::color_attribute(attr))));
            }
            "GeometryNodeGreasePencilDrawTime" => (if named(out, "Creation Time") { "init_time" } else { "delta_time" }, Kind::Float),
            "GeometryNodeGreasePencilOpacity" => (if fill { "fill_opacity" } else { "opacity" }, Kind::Float),
            "GeometryNodeGreasePencilFillID" => ("fill_id", Kind::Int),
            "GeometryNodeGreasePencilStrokeSoftness" => ("softness", Kind::Float),
            "GeometryNodeGreasePencilStrokeVisibility" => ("hide_stroke", Kind::Bool),
            "GeometryNodeSetGreasePencilColor" | "GeometryNodeSetGreasePencilSoftness" => {
                let Some(mut geo) = self.geo(frame, index, &["Grease Pencil"])? else { return Ok(Value::Geo(None)); };
                let selection = self.field(frame, index, &["Selection"])?;
                let full = self.is_const(&selection) && self.constant(&selection)? == Scalar::Bool(true);
                let mut visit = |interp: &mut Self, domain, columns: &[(&str, &Rc<Field>, bool)]| {
                    interp.store_grease_attributes(&mut geo, domain, &selection, full, columns, &mut HashMap::new(), 0)
                };
                if node.idname == "GeometryNodeSetGreasePencilSoftness" {
                    let softness = self.field(frame, index, &["Softness"])?;
                    visit(self, Domain::Face, &[("softness", &softness, false)])?;
                } else {
                    let (rgb, alpha) = simzone_values::color_fields(self.input(frame, index, find_input(node, &["Color"])?)?)?;
                    let opacity = self.field(frame, index, &["Opacity"])?;
                    let mode = self.int_input(frame, index, "Mode")?;
                    if matches!(mode, 0 | 2) {
                        visit(self, Domain::Point, &[(".ba_col_rgb.vertex_color", &rgb, false),
                            (".ba_col_a.vertex_color", &alpha, false), ("opacity", &opacity, true)])?;
                    }
                    if matches!(mode, 1 | 2) {
                        visit(self, Domain::Face, &[(".ba_col_rgb.fill_color", &rgb, false),
                            (".ba_col_a.fill_color", &alpha, false), ("fill_opacity", &opacity, true)])?;
                    }
                }
                return Ok(Value::Geo(Some(geo)));
            }
            _ => unreachable!("Grease Pencil attribute node dispatch"),
        };
        Ok(Value::Field(Rc::new(Field::Attribute(attr.into(), kind))))
    }

    fn store_grease_attributes(
        &mut self, geo: &mut Rc<Geo>, domain: Domain, selection: &Rc<Field>, full: bool,
        columns: &[(&str, &Rc<Field>, bool)], cache: &mut HashMap<*const Geo, (Rc<Geo>, Rc<Geo>)>, depth: usize,
    ) -> Result<()> {
        ensure!(depth < 64, "Grease Pencil attribute nesting limit");
        if geo.layers.is_none() && geo.components.is_empty() && geo.instances.is_none() { return Ok(()); }
        let key = Rc::as_ptr(geo);
        if let Some((_, cached)) = cache.get(&key) {
            *geo = cached.clone();
            return Ok(());
        }
        let original = geo.clone();
        charge(self.remaining, geo.size())?;
        let edited = Rc::make_mut(geo);
        if let Some(layers) = &mut edited.layers {
            for drawing in Rc::make_mut(layers).rows.iter_mut().filter_map(|layer| layer.strokes.as_mut()) {
                let mut eval = FieldEval::shared(drawing, domain, self.remaining, &mut self.normals);
                let selected = (!full).then(|| eval.bools(selection)).transpose()?;
                let mut result = Vec::with_capacity(columns.len());
                for &(name, field, opacity) in columns {
                    let kind = field.kind();
                    let values = eval.eval(field)?;
                    let (data, storage) = if let Some(mask) = selected.as_ref().filter(|mask| mask.contains(&false)) {
                        let old = match drawing.attr(name) {
                            Some(attr) => drawing.read_attr(attr, domain)?.0.convert(kind),
                            None if opacity => Data::Float(vec![1.0; values.len()]),
                            None if !mask.contains(&true) => continue,
                            None => Data::zeros(kind, values.len()),
                        };
                        (select(mask, &values, &old), Storage::Array)
                    } else {
                        let storage = eval.storage(field);
                        (Rc::unwrap_or_clone(values), storage)
                    };
                    result.push((name, data, storage));
                }
                drop(eval);
                if !result.is_empty() {
                    if Rc::strong_count(drawing) > 1 { charge(self.remaining, drawing.size())?; }
                    let drawing = Rc::make_mut(drawing);
                    for (name, data, storage) in result { drawing.set_attr(name, domain, data, storage); }
                }
            }
        }
        for part in &mut edited.components {
            self.store_grease_attributes(part, domain, selection, full, columns, cache, depth + 1)?;
        }
        if let Some(instances) = &mut edited.instances {
            for reference in instances.references.iter_mut().flatten() {
                self.store_grease_attributes(reference, domain, selection, full, columns, cache, depth + 1)?;
            }
        }
        cache.insert(key, (original, geo.clone()));
        Ok(())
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
        "FLOAT2" => {
            let values=(0..n).map(|i|attr.float::<2>(i).map(|[x,y]|[x,y,0.]))
                .collect::<Option<_>>().context("invalid grease pencil float2 attribute")?;
            add(format!(".ba_gp_vec2.{}",attr.name),Data::Vector(values));
            return Ok(());
        }
        "FLOAT4X4" => Data::Matrix(
            (0..n).map(|i|attr.float::<16>(i).map(|m|Mat4::from_cols_array(&m)))
                .collect::<Option<_>>().context("invalid grease pencil transform attribute")?,
        ),
        "FLOAT_VECTOR" => Data::Vector(
            (0..n)
                .map(|i| attr.float::<3>(i))
                .collect::<Option<_>>()
                .context("invalid grease pencil vector attribute")?,
        ),
        "FLOAT_COLOR" | "BYTE_COLOR" => {
            let rgba = (0..n)
                .map(|i| attr.color(i))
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
        ..Default::default()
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
    if let Some(deform)=gp::deform_layer(drawing).map_err(anyhow::Error::msg)? {
        out.groups=drawing.list("geometry.vertex_group_names").map(|g|g.string("name").to_owned()).collect();
        out.weights=deform.array("data").take(points).map(|vertex| {
            vertex.array("dw").take(vertex.int("totweight") as usize)
                .map(|w|(w.int("def_nr") as u32,w.float("weight"))).collect::<Vec<_>>()
        }).collect();
        charge(budget,out.weights.iter().map(Vec::len).sum())?;
    }
    read_custom_knots(drawing,out.curves.as_mut().unwrap(),budget)?;
    out.check()?;
    Ok(Some(Rc::new(out)))
}

pub(super) fn read_custom_knots(drawing:ba_blend::Value<'_>,layout:&mut mesh_nodes::CurveLayout,budget:&mut usize)->Result<()> {
    if let Some(mut bytes)=drawing.data("geometry.custom_knots") {
        let knot_modes=gp::attr(drawing,gp::GEOMETRY,"knots_mode");
        let types=gp::attr(drawing,gp::GEOMETRY,"curve_type");
        let orders=gp::attr(drawing,gp::GEOMETRY,"nurbs_order");
        let mut begin=0;
        for (i,&end) in layout.ends.iter().enumerate() {
            let count=end-begin;begin=end;
            if types.and_then(|a|a.int(i))!=Some(3) || knot_modes.and_then(|a|a.int(i))!=Some(4){continue;}
            let order=orders.and_then(|a|a.int(i)).unwrap_or(4).max(0) as usize;
            let count=count+order;
            charge(budget,count)?;
            let (values,rest)=bytes.split_at_checked(count*4).context("truncated Grease Pencil knots")?;
            let values=values.as_chunks::<4>().0.iter().map(|&w|drawing.header().endian.f32(w)).collect::<Vec<_>>();
            ensure!(values.iter().all(|v|v.is_finite()) && values.windows(2).all(|w|w[0]<=w[1]),"invalid Grease Pencil knots");
            layout.knots.insert(i,Rc::from(values));
            bytes=rest;
        }
    }
    Ok(())
}

fn adjust_strokes(strokes:&mut Geo,radius:f32,tint:[f32;4],budget:&mut usize) -> Result<()> {
    if radius!=0. {
        let n=strokes.positions.len();
        if let Some(attr)=strokes.attrs.iter_mut().find(|a|a.name=="radius") {
            let Data::Float(values)=&mut attr.data else{bail!("invalid Grease Pencil radius");};
            for value in values {*value+=radius;}
        }else{
            charge(budget,n)?;
            strokes.set_attr("radius",Domain::Point,Data::Float(vec![0.01+radius;n]),Storage::Single);
        }
    }
    let [r,g,b,a]=tint;
    if a!=0. {
        for (name,domain) in [("vertex_color",Domain::Point),("fill_color",Domain::Face)] {
            let n=strokes.domain_size(domain);
            let rgb=format!(".ba_col_rgb.{name}");
            let alpha=format!(".ba_col_a.{name}");
            if let Some(attr)=strokes.attrs.iter_mut().find(|attr|attr.name==rgb) {
                let Data::Vector(values)=&mut attr.data else{bail!("invalid Grease Pencil tint color");};
                for v in values {
                    *v=[v[0]*(1.-a)+r*a,v[1]*(1.-a)+g*a,v[2]*(1.-a)+b*a];
                }
            }else{
                charge(budget,n)?;
                strokes.set_attr(&rgb,domain,Data::Vector(vec![[r*a,g*a,b*a];n]),Storage::Single);
            }
            if let Some(attr)=strokes.attrs.iter_mut().find(|attr|attr.name==alpha) {
                let Data::Float(values)=&mut attr.data else{bail!("invalid Grease Pencil tint alpha");};
                for v in values {*v=*v*(1.-a)+a*a;}
            }else{
                charge(budget,n)?;
                strokes.set_attr(&alpha,domain,Data::Float(vec![a*a;n]),Storage::Single);
            }
        }
    }
    Ok(())
}

pub(super) fn read_layers(
    file: &Blend<'_>,
    object: ba_blend::Value<'_>,
    frame: i32,
    modifier_mode: i64,
    budget: &mut usize,
    world: impl Fn(u64)->Option<Mat4>,
) -> Result<Geo> {
    let data=object.follow("data").context("missing Grease Pencil data")?;
    let root = data
        .follow("root_group_ptr")
        .context("missing grease pencil root group")?;
    let materials:Vec<_>=if object.data("matbits").is_some_and(|v|v.iter().any(|&b|b!=0)) {
        file.object_material_slots(object).into_iter().map(|slot|slot.material).collect()
    }else{
        data.pointers("material_array")
            .take(data.int("material_array_num").clamp(0,32767) as usize).collect()
    };
    let animated=gp::animated_visibility(data);
    let mut layers = Layers { order_3d: data.int("flag") & 4 != 0, ..Layers::default() };
    let mut cache = HashMap::new();
    let radius=gp::attr(data,gp::LAYER_ATTRIBUTES,"radius_offset");
    let tint=gp::attr(data,gp::LAYER_ATTRIBUTES,"tint_color");
    let mut inverse=None;
    let mut count=0;
    let mut kept=Vec::new();
    for layer in gp::nodes(root).into_iter().filter(|l| l.ty()==gp::LAYER) {
        let index=count;
        count+=1;
        if !gp::retain_layer(layer,&animated) {continue;}
        kept.push(index);
        charge(budget,1)?;
        let rotation = euler(layer.floats("rotation"));
        let mut transform = Mat4::from_scale_rotation_translation(
            layer.floats::<3>("scale").into(),
            rotation,
            layer.floats::<3>("translation").into(),
        );
        if let Some(parent)=layer.follow("parent") {
            let inverse=if let Some(inverse)=inverse {inverse}else{
                let matrix=world(object.old()).context("missing Grease Pencil object transform")?.inverse();
                ensure!(matrix.is_finite(),"singular Grease Pencil object transform");
                inverse=Some(matrix);
                matrix
            };
            let name=layer.string("parsubstr");
            let bone=if name.is_empty(){Mat4::IDENTITY}else{
                let pose=parent.follow("pose").and_then(|p|p.list("chanbase").find(|c|c.string("name")==name))
                    .context("missing Grease Pencil layer parent bone")?;
                Mat4::from_cols_array(&pose.floats("pose_mat"))
            };
            transform=inverse*world(parent.old()).context("missing Grease Pencil layer parent transform")?
                *bone*Mat4::from_cols_array(&layer.floats("parentinv"))*transform;
        }
        let exposure=crate::dom::render::grease_pencil::node_input_frame(file,object,layer,index,frame,modifier_mode)?;
        let strokes = if let Some(drawing) = exposure.and_then(|f| gp::drawing_at(data, f.index))
        {
            let radius=radius.and_then(|a|a.float::<1>(index)).map_or(0.,|a|a[0]);
            let tint=tint.and_then(|a|a.color(index)).unwrap_or([0.;4]);
            let key=(drawing.old(),radius.to_bits(),tint.map(f32::to_bits));
            if let Some(strokes) = cache.get(&key) {
                Option::<Rc<Geo>>::clone(strokes)
            } else {
                let mut strokes = stroke_geometry(drawing, &materials, budget)?;
                if let Some(strokes)=&mut strokes && (radius!=0. || tint[3]!=0.) {
                    adjust_strokes(Rc::make_mut(strokes),radius,tint,budget)?;
                }
                cache.insert(key, strokes.clone());
                strokes
            }
        } else {
            None
        };
        layers.rows.push(Layer {
            source: Some((object.old(),data.old(),layer.old(),index)),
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
            count,
            Domain::Point,
            &mut layers.attrs,
            budget,
        )?;
    }
    if kept.len()!=count {
        for attr in &mut layers.attrs {attr.data=attr.data.gather(&kept);}
    }
    Ok(Geo {
        layers: Some(Rc::new(layers)),
        materials,
        complete: true,
        ..Geo::default()
    })
}

pub(super) fn select_curves(geo: Rc<Geo>, selection: &[bool], budget: &mut usize) -> Result<Option<Rc<Geo>>> {
    if !selection.contains(&false) {return Ok(Some(geo));}
    let curves:Vec<_>=selection.iter().enumerate().filter_map(|(i,&keep)|keep.then_some(i)).collect();
    if curves.is_empty() {return Ok(None);}
    let layout=geo.curves.as_ref().context("missing stroke curves")?;
    let mut points=Vec::new();
    let mut ends=Vec::with_capacity(curves.len());
    for &curve in &curves {
        points.extend(super::simzone_splines::spline_range(layout,curve));
        ends.push(points.len());
    }
    charge(budget,points.len())?;
    let mut result=Geo {
        positions:points.iter().map(|&i|geo.positions[i]).collect(),
        curves:Some(mesh_nodes::CurveLayout{ends,cyclic:curves.iter().map(|&i|layout.cyclic[i]).collect(),
            knots:curves.iter().enumerate().filter_map(|(new,old)|Some((new,layout.knots.get(old)?.clone()))).collect()}),
        materials:geo.materials.clone(), groups:geo.groups.clone(),
        complete:geo.complete, ..Geo::default()
    };
    if !geo.weights.is_empty() {result.weights=points.iter().map(|&i|geo.weights[i].clone()).collect();}
    for attr in &geo.attrs {
        let indices=match attr.domain {Domain::Face=>&curves,Domain::Point=>&points,_=>continue};
        charge(budget,indices.len())?;
        result.set_attr(&attr.name,attr.domain,attr.data.gather(indices),attr.storage);
    }
    Ok(Some(Rc::new(result)))
}

pub(super) fn join(parts: &[Rc<Geo>], budget: &mut usize) -> Result<Geo> {
    let order_3d = parts.first().and_then(|geo| geo.layers.as_ref()).is_some_and(|layers| layers.order_3d);
    let mut out = Layers { order_3d, ..Layers::default() };
    let mut materials = Vec::new();
    let mut schemas = std::collections::BTreeMap::new();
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
        // Realize Instances keeps duplicate Grease Pencil layer names.
        out.rows.extend(layers.rows.iter().cloned());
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
