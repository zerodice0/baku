//! Native Grease Pencil component access for drawing consumers and bake targets.
use super::*;
use ba_blend::grease_pencil::{self as gp, AttrType};
use mesh_nodes::Attr;

pub(crate) type Column = (String, AttrType, u8, Vec<u8>);

pub(crate) struct LayerDrawing {
    pub name: String,
    pub source: Option<(u64,u64,u64,usize)>,
    pub opacity: f32,
    pub transform: Mat4,
    pub materials: Vec<u64>,
    pub offsets: Vec<usize>,
    pub columns: Vec<Column>,
    pub knots: std::collections::BTreeMap<usize,Rc<[f32]>>,
    pub groups: Vec<String>,
    pub weights: Vec<Vec<(usize, f32)>>,
    pub has_drawing: bool,
}

fn visible_modifier(m: ba_blend::Value<'_>, mode: i64) -> bool {
    m.int("modifier.mode") & mode != 0 && (m.ty() != "NodesModifierData" || m.ptr("node_group") != 0)
}

fn geometry_modifier(m: ba_blend::Value<'_>) -> bool {
    m.ty() == "GreasePencilTimeModifierData" || grease_node_modifiers::supports(m)
}

fn stack(
    file: &Blend<'_>, object: u64, frame: i32, mode: i64, context: &NodesContext<'_>,
    budget: &mut usize, allow_modifier_only: bool,
) -> Result<Option<Geo>> {
    let raw = file.get(object).context("missing Geometry Nodes modifier object")?;
    let mods = raw.list("modifiers").filter(|&m| visible_modifier(m, mode)).collect::<Vec<_>>();
    let first = match mods.iter().position(|m| m.ty() == "NodesModifierData") {
        Some(first) => first,
        None if allow_modifier_only && raw.int("type") == 30 && !mods.is_empty()
            && mods.iter().all(|&m| geometry_modifier(m)) => mods.len(),
        None => return Ok(None),
    };
    let mesh;
    let mut input = match raw.int("type") {
        0 => Input::Geo(Box::default()),
        1 => {
            mesh = super::super::mesh_before_modifier(file, object, mods[first].old())?;
            Input::Mesh(&mesh, None)
        }
        27 => Input::Geo(Box::new(gn_surface_curves::read_controls(raw.follow("data").context("missing Curves data")?,budget)?)),
        30 => Input::Geo(Box::new(simzone_layers::read_layers(file,raw,frame,mode,budget,|id|context.worlds.get(&id).copied()
                .or_else(||file.object_world(id).map(|m|Mat4::from_cols_array_2d(&m))))?)),
        _ => bail!("unsupported input object type for instance evaluation"),
    };
    let grease=raw.int("type")==30;
    if grease {
        let prefix=&mods[..first];
        let layer_count=prefix.iter().any(|m|m.ty()=="GreasePencilOffsetModifierData" && m.int("offset_mode")==1)
            .then(||raw.follow("data")?.follow("root_group_ptr").map(|root|gp::nodes(root).into_iter().filter(|l|l.ty()==gp::LAYER).count())).flatten();
        let mut seen_modifier=false;
        let retimes_modified=prefix.iter().any(|m|{
            if m.ty()=="GreasePencilTimeModifierData"{seen_modifier}else{seen_modifier=true;false}
        });
        let filtered=retimes_modified.then(||crate::dom::render::grease_pencil::node_input_modifier_layers(file,raw,prefix,frame)).transpose()?;
        for &m in prefix.iter().filter(|m|m.ty()!="GreasePencilTimeModifierData"){
            let layers=filtered.as_ref().and_then(|f|f.get(&m.old()));
            if layers.is_some_and(HashSet::is_empty){continue;}
            ensure!(grease_node_modifiers::supports(m),"unsupported {} before Geometry Nodes",m.ty());
            let Input::Geo(geo)=&mut input else{unreachable!()};
            grease_node_modifiers::apply(file,geo,m,raw.id_name(),layers,layer_count,budget)?;
        }
    }else{
        ensure!(raw.int("type")==1 || first==0,"unsupported modifiers before Geometry Nodes on a non-mesh object");
    }
    ensure!(!context.active.borrow().contains(&object), "cyclic Geometry Nodes object dependency");
    context.active.borrow_mut().push(object);
    let result = (|| {
        for &modifier in &mods[first..] {
            if grease && grease_node_modifiers::supports(modifier) {
                let Input::Geo(geo)=&mut input else{unreachable!()};
                grease_node_modifiers::apply(file,geo,modifier,raw.id_name(),None,None,budget)?;
                continue;
            }
            ensure!(modifier.ty()=="NodesModifierData", "unsupported {} after Geometry Nodes",modifier.ty());
            if let Some(geometry)=evaluate(file,modifier.old(),input,budget,Some(context),object) {
                input=Input::Geo(Box::new(geometry?));
            }else{
                bail!("Geometry Nodes modifier has no node group");
            }
        }
        let Input::Geo(geo)=input else {unreachable!()};
        Ok(Some(*geo))
    })();
    context.active.borrow_mut().pop();
    result
}

pub(super) fn object_geometry(file: &Blend<'_>, object:u64, frame:i32, context:&NodesContext<'_>, budget:&mut usize)->Result<Option<Geo>> {
    stack(file,object,frame,1,context,budget,false)
}

pub(crate) fn has_nodes(raw:ba_blend::Value<'_>)->bool {
    raw.list("modifiers").any(|m|m.ty()=="NodesModifierData" && m.ptr("node_group")!=0 && m.int("modifier.mode")&1!=0)
}

fn with_context<T>(file:&Blend<'_>,world:impl Fn(u64)->Option<Mat4>,run:impl FnOnce(&NodesContext<'_>)->Result<T>)->Result<T> {
    let objects=file.objects().collect::<Vec<_>>();
    let worlds=objects.iter().filter_map(|o|Some((o.old,world(o.old)?))).collect();
    run(&NodesContext::new(&objects,&HashMap::new(),&worlds,&HashMap::new()))
}

pub(crate) struct EvaluatedInk(Option<Rc<Geo>>);

pub(crate) struct InkLayerView<'a> {
    pub name: &'a str,
    pub source: Option<u64>,
    pub opacity: f32,
    pub blend_mode: i8,
    pub transform: Mat4,
    pub drawing: Option<InkDrawingView<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct InkDrawingView<'a>(&'a Geo);

#[derive(Clone, Copy)]
pub(crate) struct InkColumn<'a>(&'a Data);

impl InkColumn<'_> {
    pub(crate) fn int(self, index: usize) -> Option<i32> {
        match self.0 {
            Data::Int(v) => v.get(index).copied(),
            Data::Bool(v) => v.get(index).map(|&value| i32::from(value)),
            _ => None,
        }
    }

    pub(crate) fn float<const N: usize>(self, index: usize) -> Option<[f32; N]> {
        let data: &[f32] = match self.0 {
            Data::Float(v) => std::slice::from_ref(v.get(index)?),
            Data::Vector(v) => v.get(index)?,
            _ => return None,
        };
        data.get(..N)?.try_into().ok()
    }
}

impl<'a> InkDrawingView<'a> {
    pub(crate) fn materials(self) -> &'a [u64] { &self.0.materials }
    pub(crate) fn positions(self) -> &'a [[f32; 3]] { &self.0.positions }
    pub(crate) fn ends(self) -> &'a [usize] { &self.0.curves.as_ref().expect("ink drawing curves").ends }

    pub(crate) fn cyclic(self, curve: usize) -> bool {
        self.0.curves.as_ref().expect("ink drawing curves").cyclic[curve]
    }

    pub(crate) fn knots(self, curve: usize) -> Option<&'a [f32]> {
        self.0.curves.as_ref()?.knots.get(&curve).map(Rc::as_ref)
    }

    pub(crate) fn column(self, name: &str) -> Option<InkColumn<'a>> {
        let name = match name {
            "uv_translation" => ".ba_f2.uv_translation",
            "uv_scale" => ".ba_f2.uv_scale",
            _ => name,
        };
        self.0.attr(name).map(|v| InkColumn(&v.data))
    }

    pub(crate) fn color(self, fill: bool, index: usize) -> Option<[f32; 4]> {
        let (rgb, alpha) = if fill { (".ba_col_rgb.fill_color", ".ba_col_a.fill_color") }
            else { (".ba_col_rgb.vertex_color", ".ba_col_a.vertex_color") };
        let [r, g, b] = self.column(rgb)?.float(index)?;
        let [a] = self.column(alpha)?.float(index)?;
        Some([r, g, b, a])
    }
}

impl EvaluatedInk {
    pub(crate) fn order_3d(&self) -> bool {
        self.0.as_ref().and_then(|geo| geo.layers.as_ref()).is_some_and(|layers| layers.order_3d)
    }

    pub(crate) fn layers(&self) -> impl Iterator<Item = InkLayerView<'_>> {
        self.0.iter().flat_map(|geo| geo.layers.iter()).flat_map(|layers| &layers.rows).map(|row| InkLayerView {
            name: &row.name, source: row.source.map(|(_, _, id, _)| id), opacity: row.opacity,
            blend_mode: row.blend_mode, transform: row.transform,
            drawing: row.strokes.as_deref().filter(|geo| geo.curves.is_some()).map(InkDrawingView),
        })
    }
}

pub(crate) fn evaluated_ink(
    file: &Blend<'_>, object: u64, frame: i32, mode: i64, world: impl Fn(u64)->Option<Mat4>,
) -> Result<Option<EvaluatedInk>> {
    if !file.get(object).is_some_and(|object| {
        let (mut any, mut supported) = (false, true);
        for modifier in object.list("modifiers").filter(|&m| visible_modifier(m, mode)) {
            if modifier.ty() == "NodesModifierData" { return true; }
            any = true;
            supported &= geometry_modifier(modifier);
        }
        any && supported
    }) { return Ok(None); }
    with_context(file, world, |context| {
        let budget = &mut (4*gp::MAX_POINTS);
        let Some(geo) = stack(file, object, frame, mode, context, budget, true)? else { return Ok(None); };
        let layers = simzone_components::select_component(&Rc::new(geo), simzone_components::Component::Layers, budget)?;
        Ok(Some(EvaluatedInk(layers)))
    })
}

pub(crate) fn drawings(
    file:&Blend<'_>, object:u64, frame:i32, world:impl Fn(u64)->Option<Mat4>, export:bool,
) -> Result<Option<(bool, Vec<LayerDrawing>)>> {
    let Some(ink) = evaluated_ink(file, object, frame, 1, world)? else { return Ok(None); };
    let order_3d = ink.order_3d();
    let budget = &mut (4*gp::MAX_POINTS);
    let Some(geo) = ink.0 else { return Ok(Some((order_3d, Vec::new()))); };
        let layers=geo.layers.as_ref().context("missing Grease Pencil layer component")?;
        let result=layers.rows.iter().map(|layer| {
            let mut drawing=LayerDrawing {
                name:layer.name.clone(),source:layer.source,opacity:layer.opacity,transform:layer.transform,
                materials:Vec::new(),offsets:vec![0],columns:Vec::new(),knots:Default::default(),groups:Vec::new(),weights:Vec::new(),
                has_drawing:layer.strokes.is_some(),
            };
            if let Some(strokes)=layer.strokes.as_deref() {lower(strokes,export,budget,&mut drawing)?;}
            Ok(drawing)
        }).collect::<Result<_>>()?;
    Ok(Some((order_3d, result)))
}
 
pub(crate) fn instance_sources(file:&Blend<'_>,object:u64,frame:i32,world:impl Fn(u64)->Option<Mat4>)->Result<Option<Vec<u64>>> {
    with_context(file,world,|context| {
        let Some(geo)=stack(file,object,frame,1,context,&mut (4*gp::MAX_POINTS),false)? else {return Ok(None);};
        let mut result=Vec::new();
        let mut seen=HashSet::new();
        let mut pending=vec![&geo];
        let mut has_instances=false;
        while let Some(geo)=pending.pop() {
            if !seen.insert(std::ptr::from_ref(geo)) {continue;}
            if geo.instance_origin!=0 {result.push(geo.instance_origin);}
            pending.extend(geo.components.iter().map(|g|g.as_ref()));
            if let Some(instances)=&geo.instances {
                has_instances|=!instances.handles.is_empty();
                let mut used=HashSet::new();
                for &handle in &instances.handles {
                    if used.insert(handle) && let Some(Some(reference))=instances.references.get(handle as usize) {
                        pending.push(reference.as_ref());
                    }
                }
            }
        }
        Ok(has_instances.then_some(result))
    })
}

pub(crate) fn mesh_has_domain(file:&Blend<'_>,object:u64,faces:bool,world:impl Fn(u64)->Option<Mat4>)->Result<bool> {
    with_context(file,world,|context| {
        let mesh=super::super::target_mesh(file,object,&mut (4*gp::MAX_POINTS),context)?;
        Ok(if faces {mesh.face_offsets.len()>1}else{!mesh.positions.is_empty()})
    })
}

fn lower(strokes:&Geo,export:bool,budget:&mut usize,drawing:&mut LayerDrawing)->Result<()> {
    let curves=strokes.curves.as_ref().context("Grease Pencil layer has no curve geometry")?;
    charge(budget,strokes.positions.len())?;
    drawing.offsets.extend(&curves.ends);
    drawing.materials=strokes.materials.clone();
    drawing.columns.push(("position".into(),AttrType(7),0,strokes.positions.iter().flatten().flat_map(|n|n.to_le_bytes()).collect()));
    drawing.columns.push(("cyclic".into(),AttrType(0),4,curves.cyclic.iter().map(|&b|u8::from(b)).collect()));
    if !strokes.attrs.iter().any(|a|a.name=="curve_type") {
        drawing.columns.push(("curve_type".into(),AttrType(1),4,vec![0;curves.ends.len()]));
    }
    for Attr{name,domain,data,..} in &strokes.attrs {
        if matches!(name.as_str(),"position"|"cyclic") || name.starts_with(".ba_col_a.") {continue;}
        if name=="knots_mode" && let Data::Int(modes)=data && modes.contains(&4) {
            let order=strokes.attr("nurbs_order").and_then(|a|match &a.data {Data::Int(v)=>Some(v.as_slice()),_=>None});
            let types=strokes.attr("curve_type").and_then(|a|match &a.data {Data::Int(v)=>Some(v.as_slice()),_=>None});
            for (i,(&mode,r)) in modes.iter().zip(drawing.offsets.windows(2)).enumerate() {
                if mode!=4 || types.and_then(|v|v.get(i))!=Some(&3){continue;}
                let n=r[1]-r[0]+order.and_then(|v|v.get(i)).copied().unwrap_or(4).max(0) as usize;
                let values=curves.knots.get(&i).filter(|values|values.len()==n).context("missing custom Grease Pencil knot vector")?;
                drawing.knots.insert(i,values.clone());
            }
        }
        let domain=match domain {Domain::Point=>0,Domain::Face=>4,_=>bail!("unexpected Grease Pencil attribute domain")};
        if let Some(name)=name.strip_prefix(".ba_col_rgb.") {
            let Data::Vector(rgb)=data else {bail!("expected color RGB data");};
            let alpha=strokes.attrs.iter().find(|a|a.name.strip_prefix(".ba_col_a.")==Some(name));
            let alpha=match alpha.map(|a|&a.data) {Some(Data::Float(a))=>Some(a),_=>None};
            let bytes=rgb.iter().enumerate().flat_map(|(i,&[r,g,b])|[r,g,b,alpha.and_then(|a|a.get(i)).copied().unwrap_or(1.)].into_iter().flat_map(f32::to_le_bytes)).collect();
            drawing.columns.push((name.into(),AttrType(10),domain,bytes));
            continue;
        }
        charge(budget,data.len())?;
        if let Some(name)=name.strip_prefix(".ba_gp_vec2.") {
            let Data::Vector(values)=data else{bail!("invalid Grease Pencil float2 storage");};
            let bytes=values.iter().flat_map(|&[x,y,_]|[x,y].into_iter().flat_map(f32::to_le_bytes)).collect();
            drawing.columns.push((name.into(),AttrType(6),domain,bytes));
            continue;
        }
        let (kind,bytes)=match data {
            Data::Bool(v)=>(0,v.iter().map(|&b|u8::from(b)).collect()),
            Data::Int(v) if matches!(name.as_str(),"curve_type"|"start_cap"|"end_cap"|"handle_type_left"|"handle_type_right"|"nurbs_order"|"knots_mode") => (
                1,v.iter().map(|&x|x as u8).collect()),
            Data::Int(v)=>(3,v.iter().flat_map(|&x|x.to_le_bytes()).collect()),
            Data::Float(v)=>(5,v.iter().flat_map(|&x|x.to_le_bytes()).collect()),
            Data::Vector(v)=>(7,v.iter().flatten().flat_map(|&x|x.to_le_bytes()).collect()),
            Data::Matrix(v)=>(8,v.iter().flat_map(|m|m.to_cols_array().into_iter().flat_map(f32::to_le_bytes)).collect()),
        };
        drawing.columns.push((name.clone(),AttrType(kind),domain,bytes));
    }
    if !export && !strokes.groups.is_empty() {
        drawing.groups=strokes.groups.clone();
        drawing.weights=strokes.weights.iter().map(|p|p.iter().map(|&(i,w)|(i as usize,w)).collect()).collect();
    }
    Ok(())
}
