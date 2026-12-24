use super::{gn_volume::{FloatGrid, VolumeComponent, VolumeGeo, self}, simzone_components::{Component, select_component}, *};

fn geometry(geo: Geo) -> Value {
    Value::Geo(Some(Rc::new(geo)))
}

fn volume(grids: VolumeGeo) -> Value {
    geometry(Geo { volume: Some(VolumeComponent::Grids(grids)), complete: true, ..Geo::default() })
}

fn grid(grid: FloatGrid) -> Value {
    Value::Grid(Some(Rc::new(grid)))
}

fn field(field: Field) -> Value {
    Value::Field(Rc::new(field))
}

impl FieldEval<'_> {
    pub(super) fn sample_grid(&mut self, grid: Option<&FloatGrid>, interpolation: i32, position: &Rc<Field>) -> Result<Data> {
        let Some(grid) = grid else { return Ok(Data::zeros(Kind::Float, self.geo.domain_size(self.domain))); };
        let position = self.eval(position)?;
        let inverse = grid.transform.inverse();
        Ok(Data::Float(vectors(&position)?.iter().map(|&p| grid.sample_world(&inverse, p, interpolation)).collect()))
    }

    pub(super) fn sample_grid_index(&mut self, grid: Option<&FloatGrid>, coords: &[Rc<Field>; 3]) -> Result<Data> {
        let count = self.geo.domain_size(self.domain);
        let Some(grid) = grid else { return Ok(Data::zeros(Kind::Float, count)); };
        let [x, y, z] = [self.eval(&coords[0])?, self.eval(&coords[1])?, self.eval(&coords[2])?];
        let (Data::Int(x), Data::Int(y), Data::Int(z)) = (&*x, &*y, &*z) else { bail!("invalid grid index") };
        Ok(Data::Float((0..count).map(|i| grid.get_ijk(x[i], y[i], z[i])).collect()))
    }
}

impl Interp<'_, '_> {
    fn grid_input(&mut self, frame: &Rc<Frame>, index: usize, name: &str) -> Result<Option<Rc<FloatGrid>>> {
        let socket = find_input(&frame.tree.nodes[index], &[name])?;
        match self.input(frame, index, socket)? {
            Value::Grid(grid) => Ok(grid),
            // Blender uses a Float socket with a Grid structure; its unlinked
            // numeric default does not supply a grid.
            Value::Field(_) if frame.tree.links_to.get(&socket.old).is_none_or(Vec::is_empty) => Ok(None),
            _ => bail!("expected a float grid"),
        }
    }

    pub(super) fn optional_mode(&mut self, frame: &Rc<Frame>, index: usize, name: &str, default: i32) -> Result<i32> {
        if frame.tree.nodes[index].input(name).is_some() { self.int_input(frame, index, name) }
        else { Ok(default) }
    }

    fn optional_bool(&mut self, frame: &Rc<Frame>, index: usize, name: &str) -> Result<bool> {
        if frame.tree.nodes[index].input(name).is_some() { self.bool_input(frame, index, name) }
        else { Ok(false) }
    }

    fn volume_component(&mut self, geo: &Rc<Geo>) -> Result<Option<Rc<Geo>>> {
        select_component(geo, Component::Volume, self.remaining)
    }

    pub(super) fn volume_node(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let empty = Value::Geo(None);
        let no_grid = Value::Grid(None);
        Ok(match node.idname.as_str() {
            "GeometryNodeMeshToVolume" | "GeometryNodeMeshToSDFGrid" | "GeometryNodeMeshToDensityGrid" => {
                let is_volume = node.idname == "GeometryNodeMeshToVolume";
                let Some(geo) = self.geo(frame, index, &["Mesh"])? else { return Ok(if is_volume { empty } else { no_grid }); };
                let Some(mesh) = select_component(&geo, Component::Mesh, self.remaining)? else { return Ok(if is_volume { empty } else { no_grid }); };
                let vs = self.float_input(frame, index, "Voxel Size")?;
                if is_volume {
                    let density = self.float_input(frame, index, "Density")?;
                    let mode = self.optional_mode(frame, index, "Resolution Mode", i32::from(node.custom1))?;
                    let va = self.float_input(frame, index, "Voxel Amount")?;
                    let band = self.float_input(frame, index, "Interior Band Width")?;
                    volume(gn_volume::mesh_to_volume(&mesh, density, mode, vs, va, band, self.remaining)?)
                } else if node.idname == "GeometryNodeMeshToSDFGrid" {
                    let band = self.int_input(frame, index, "Band Width")?;
                    grid(gn_volume::mesh_to_sdf_grid(&mesh, vs, band, self.remaining)?)
                } else {
                    let density = self.float_input(frame, index, "Density")?;
                    let width = self.float_input(frame, index, "Gradient Width")?;
                    grid(gn_volume::mesh_to_density_grid(&mesh, density, vs, width, self.remaining)?)
                }
            }
            "GeometryNodePointsToVolume" | "GeometryNodePointsToSDFGrid" => {
                let is_volume = node.idname == "GeometryNodePointsToVolume";
                let Some(geo) = self.geo(frame, index, &["Points"])? else { return Ok(if is_volume { empty } else { no_grid }); };
                let rf = self.field(frame, index, &["Radius"])?;
                let vs = self.float_input(frame, index, "Voxel Size")?;
                let (density, mode, va) = if is_volume {
                    (self.float_input(frame, index, "Density")?,
                     self.optional_mode(frame, index, "Resolution Mode", i32::from(node.custom1))?,
                     self.float_input(frame, index, "Voxel Amount")?)
                } else { (0., 0, 0.) };
                let mut positions = Vec::new();
                let mut radii = Vec::new();
                for component in std::iter::once(&geo).chain(&geo.components) {
                    if component.positions.is_empty() || !matches!(simzone_components::kind(component), Component::Mesh | Component::Points) { continue; }
                    charge(self.remaining, component.positions.len())?;
                    let values = FieldEval::shared(component, Domain::Point, self.remaining, &mut self.normals).eval(&rf)?;
                    positions.extend_from_slice(&component.positions);
                    radii.extend_from_slice(floats(&values)?);
                }
                if is_volume {
                    volume(gn_volume::points_to_volume(&positions, &radii, density, mode, vs, va, self.remaining)?)
                } else {
                    grid(gn_volume::points_to_sdf_grid(&positions, &radii, vs, self.remaining)?)
                }
            }
            "GeometryNodeVolumeCube" => {
                let density = self.field(frame, index, &["Density"])?;
                let background = self.float_input(frame, index, "Background")?;
                let min = self.vector_input(frame, index, "Min")?.to_array();
                let max = self.vector_input(frame, index, "Max")?.to_array();
                let dims = [self.int_input(frame, index, "Resolution X")?, self.int_input(frame, index, "Resolution Y")?, self.int_input(frame, index, "Resolution Z")?].map(|n| n.max(2) as usize);
                let (positions, transform) = gn_volume::volume_cube_coords(min, max, dims, self.remaining)?;
                let support = Geo { positions, cloud: true, complete: true, ..Geo::default() };
                let evaluated = evaluate_field(&support, Domain::Point, &density, self.remaining)?;
                let values = match Rc::try_unwrap(evaluated) {
                    Ok(Data::Float(v)) => v,
                    Ok(_) => bail!("invalid density field"),
                    Err(data) => floats(&data)?.to_vec(),
                };
                let active = values.iter().map(|&v| (v - background).abs() > 1e-7).collect();
                volume(VolumeGeo::single("density", FloatGrid { dims, origin_ijk: [0; 3], transform, background, is_sdf: false, values, active }))
            }
            "GeometryNodeVolumeToMesh" | "GeometryNodeGridToMesh" => {
                let threshold = self.float_input(frame, index, "Threshold")?;
                let adaptivity = self.float_input(frame, index, "Adaptivity")?;
                let mut mesh = if node.idname == "GeometryNodeVolumeToMesh" {
                    let Some(geo) = self.geo(frame, index, &["Volume"])? else { return Ok(empty); };
                    let Some(vol) = self.volume_component(&geo)? else { return Ok(empty); };
                    let mode = self.optional_mode(frame, index, "Resolution Mode", i32::from(node.custom1))?;
                    let vs = self.float_input(frame, index, "Voxel Size")?;
                    let va = self.float_input(frame, index, "Voxel Amount")?;
                    let grids = vol.volume.as_ref().unwrap().grids()?;
                    let mut mesh = gn_volume::volume_to_mesh(grids, mode, vs, va, threshold, adaptivity, self.remaining)?;
                    mesh.materials.clone_from(&vol.materials);
                    mesh
                } else {
                    let Some(g) = self.grid_input(frame, index, "Grid")? else { return Ok(empty); };
                    gn_volume::grid_to_mesh(&g, threshold, adaptivity, self.remaining)?
                };
                if mesh.positions.is_empty() { return Ok(empty); }
                mesh.complete = true;
                geometry(mesh)
            }
            "GeometryNodeGridToPoints" => {
                let prefix = format!(".anon.{}.{:x}.", frame.id, node.old);
                if !is_geometry(out) {
                    return Ok(field(Field::Attribute(format!("{prefix}{}", out.name), socket_kind(out).context("invalid grid attribute socket")?)));
                }
                let Some(g) = self.grid_input(frame, index, "Grid")? else { return Ok(empty); };
                geometry(gn_volume::grid_to_points(&g, &prefix, self.remaining)?)
            }
            "GeometryNodeGridInfo" => {
                let g = self.grid_input(frame, index, "Grid")?;
                if named(out, "Transform") { Value::Matrix(g.map_or(Mat4::IDENTITY, |g| g.transform)) }
                else { literal(Scalar::Float(g.map_or(0., |g| g.background))) }
            }
            "GeometryNodeGetNamedGrid" => {
                let geo = self.geo(frame, index, &["Volume"])?;
                let name = self.text(frame, index, "Name")?;
                let remove = self.optional_bool(frame, index, "Remove")?;
                let Some(geo) = geo else { return Ok(if is_geometry(out) { empty } else { no_grid }); };
                if !is_geometry(out) {
                    let Some(vol) = self.volume_component(&geo)? else { return Ok(no_grid); };
                    Value::Grid(vol.volume.as_ref().unwrap().grids()?.get(&name))
                } else if !remove {
                    Value::Geo(Some(geo))
                } else {
                    self.edit_volume(&geo, |volume| {
                        if let Some(volume) = volume { volume.grids_mut()?.remove(&name); }
                        Ok(None)
                    })?
                }
            }
            "GeometryNodeStoreNamedGrid" => {
                let geo = self.geo(frame, index, &["Volume"])?;
                let name = self.text(frame, index, "Name")?;
                let new_grid = self.grid_input(frame, index, "Grid")?;
                let (Some(new_grid), false) = (new_grid, name.is_empty()) else { return Ok(Value::Geo(geo)); };
                let store = |vol: Option<&mut VolumeComponent>| {
                    if let Some(vol) = vol {
                        vol.grids_mut()?.insert(&name, new_grid);
                        Ok(None)
                    } else {
                        let mut grids = VolumeGeo::default();
                        grids.insert(&name, new_grid);
                        Ok(Some(VolumeComponent::Grids(grids)))
                    }
                };
                if let Some(geo) = geo { self.edit_volume(&geo, store)? }
                else { geometry(Geo { volume: store(None)?, complete: true, ..Geo::default() }) }
            }
            "GeometryNodeSampleGrid" => {
                let g = self.grid_input(frame, index, "Grid")?;
                let interp = self.optional_mode(frame, index, "Interpolation", 1)?;
                let position = self.field_or(frame, index, "Position", Field::Position)?;
                field(Field::SampleGrid(g, interp, position))
            }
            "GeometryNodeSampleGridIndex" => {
                let g = self.grid_input(frame, index, "Grid")?;
                let coords = [self.field(frame, index, &["X"])?, self.field(frame, index, &["Y"])?, self.field(frame, index, &["Z"])?];
                field(Field::SampleGridIndex(g, coords))
            }
            "GeometryNodeSDFGridBoolean" => {
                let op = i32::from(node.custom1);
                let mut operands = Vec::new();
                if op == 2 && let Some(g) = self.grid_input(frame, index, "Grid 1")? { operands.push(g); }
                let input = find_input(node, &["Grid 2", "Grid"])?;
                if let Some(links) = frame.tree.links_to.get(&input.old) {
                    for link in links {
                        let from = *frame.tree.by_old.get(&link.from_node).context("missing grid operand")?;
                        if let Value::Grid(Some(g)) = self.output(frame, from, link.from_socket)? { operands.push(g); }
                    }
                }
                if operands.len() <= 1 { return Ok(Value::Grid(operands.pop())); }
                let operands: Vec<_> = operands.iter().map(Rc::as_ref).collect();
                grid(gn_volume::sdf_grid_boolean(op, &operands, self.remaining)?)
            }
            "GeometryNodeSetGridTransform" => {
                let transform = self.matrix_input(frame, index, &["Transform"])?;
                let valid = transform.determinant().is_finite() && transform.determinant() != 0.0
                    && transform.row(3) == glam::Vec4::W;
                if named(out, "Is Valid") { return Ok(literal(Scalar::Bool(valid))); }
                let Some(mut g) = self.grid_input(frame, index, "Grid")? else { return Ok(no_grid); };
                if valid && g.transform != transform {
                    charge(self.remaining, g.len())?;
                    Rc::make_mut(&mut g).transform = transform;
                }
                Value::Grid(Some(g))
            }
            "GeometryNodeSetGridBackground" => {
                let Some(g) = self.grid_input(frame, index, "Grid")? else { return Ok(no_grid); };
                let b = self.float_input(frame, index, "Background")?;
                let update = self.optional_bool(frame, index, "Update Inactive")?;
                if g.background == b { return Ok(Value::Grid(Some(g))); }
                charge(self.remaining, g.len())?;
                grid(gn_volume::set_grid_background(&g, b, update))
            }
            "GeometryNodeSDFGridOffset" => {
                let Some(g) = self.grid_input(frame, index, "Grid")? else { return Ok(no_grid); };
                let distance = self.float_input(frame, index, "Distance")?;
                if distance == 0.0 { return Ok(Value::Grid(Some(g))); }
                charge(self.remaining, g.len())?;
                grid(gn_volume::sdf_grid_offset(&g, distance))
            }
            "GeometryNodeSDFGridMean" | "GeometryNodeSDFGridMedian" | "GeometryNodeSDFGridLaplacian"
            | "GeometryNodeSDFGridMeanCurvature" | "GeometryNodeSDFGridFillet" => {
                let Some(g) = self.grid_input(frame, index, "Grid")? else { return Ok(no_grid); };
                let iterations = self.int_input(frame, index, "Iterations")?.max(0);
                let width = self.optional_mode(frame, index, "Width", 1)?.max(0);
                if iterations == 0 || width == 0 || g.is_empty() { return Ok(Value::Grid(Some(g))); }
                let side = (width as usize).saturating_mul(2).saturating_add(1);
                charge(self.remaining, g.len().saturating_mul(iterations as usize).saturating_mul(side.saturating_pow(3)))?;
                let result = match node.idname.as_str() {
                    "GeometryNodeSDFGridMean" => gn_volume::sdf_grid_mean(&g, width, iterations),
                    "GeometryNodeSDFGridMedian" => gn_volume::sdf_grid_median(&g, width, iterations),
                    "GeometryNodeSDFGridLaplacian" => gn_volume::sdf_grid_smooth(&g, iterations, 0),
                    "GeometryNodeSDFGridMeanCurvature" => gn_volume::sdf_grid_smooth(&g, iterations, 1),
                    "GeometryNodeSDFGridFillet" => gn_volume::sdf_grid_smooth(&g, iterations, 2),
                    _ => unreachable!(),
                };
                grid(result)
            }
            _ => unreachable!("volume node dispatch"),
        })
    }

    fn edit_volume(&mut self, geo: &Rc<Geo>, f: impl FnOnce(Option<&mut VolumeComponent>) -> Result<Option<VolumeComponent>>) -> Result<Value> {
        let mut result = self.copy(geo)?;
        if let Some(vol) = &mut result.volume { f(Some(vol))?; }
        else if let Some(component) = result.components.iter_mut().find(|c| c.volume.is_some()) {
            f(Rc::make_mut(component).volume.as_mut())?;
        } else if let Some(vol) = f(None)? {
            if simzone_components::has_component(geo) {
                result.components.push(Rc::new(Geo { volume: Some(vol), complete: true, ..Geo::default() }));
            } else {
                result.volume = Some(vol);
            }
        }
        Ok(geometry(result))
    }
}
