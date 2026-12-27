use super::{gn_grid_ops::{self, TypedGrid}, gn_poisson::voxel_index, gn_volume::{FloatGrid, VolumeComponent, VolumeGeo, VoxelTile, self}, simzone_components::{Component, select_component}, *};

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

fn named_grid(volume: &VolumeComponent, name: &str, budget: &mut usize) -> Result<Value> {
    use ba_manta::cache::vdb::{DecodedGrid, DenseGrid};
    fn parts<T>(g: DenseGrid<T>, budget: &mut usize) -> Result<(FloatGrid, T, Vec<T>)> {
        charge(budget, g.values.len())?;
        let transform = Mat4::from_cols_array(&g.transform.map(|value| value as f32));
        ensure!(transform.is_finite() && transform.determinant() != 0.0, "invalid named grid transform");
        let topology = FloatGrid {
            dims: g.dims, origin_ijk: g.origin, transform, background: 0.0, is_sdf: g.level_set,
            active: g.active, values: Vec::new(),
            tiles: g.active_tiles.into_iter().map(|(origin, extent)| VoxelTile { origin, extent }).collect(),
        };
        Ok((topology, g.background, g.values))
    }

    let decoded = match volume {
        VolumeComponent::Grids(grids) => return Ok(Value::Grid(grids.get(name))),
        VolumeComponent::Archive { bytes, .. } => ba_manta::cache::vdb::named_grid(bytes, name, *budget)?,
    };
    let (topology, background, values) = match decoded {
        Some(DecodedGrid::Float(g)) => {
            let (mut topology, background, values) = parts(g, budget)?;
            topology.background = background;
            topology.values = values;
            return Ok(grid(topology));
        }
        Some(DecodedGrid::Bool(g)) => {
            let (topology, background, values) = parts(g, budget)?;
            (topology, Scalar::Bool(background), Data::Bool(values))
        }
        Some(DecodedGrid::Int(g)) => {
            let (topology, background, values) = parts(g, budget)?;
            (topology, Scalar::Int(background), Data::Int(values))
        }
        Some(DecodedGrid::Vector(g)) => {
            let (topology, background, values) = parts(g, budget)?;
            (topology, Scalar::Vector(background), Data::Vector(values))
        }
        Some(DecodedGrid::Mask(_)) | None => return Ok(Value::Grid(None)),
    };
    Ok(Value::TypedGrid(Rc::new(TypedGrid { topology, background, values })))
}

pub(super) fn convert_grid(value: Value, kind: Kind, budget: &mut usize) -> Result<Value> {
    if !matches!(kind, Kind::Float | Kind::Bool | Kind::Vector | Kind::Int) {
        return Ok(Value::Grid(None));
    }
    let (mut topology, background, values) = match value {
        value @ Value::Grid(None) => return Ok(value),
        value @ Value::Grid(Some(_)) if kind == Kind::Float => return Ok(value),
        Value::Grid(Some(g)) => {
            charge(budget, g.len())?;
            let background = Data::Float(vec![g.background]);
            let mut topology = Rc::unwrap_or_clone(g);
            let values = Data::Float(std::mem::take(&mut topology.values));
            (topology, background, values)
        }
        Value::TypedGrid(g) if g.values.kind() == kind => return Ok(Value::TypedGrid(g)),
        Value::TypedGrid(g) => {
            charge(budget, g.topology.len())?;
            let background = match g.background {
                Scalar::Bool(v) => Data::Bool(vec![v]), Scalar::Int(v) => Data::Int(vec![v]),
                Scalar::Vector(v) => Data::Vector(vec![v]), Scalar::Float(v) => Data::Float(vec![v]),
            };
            let g = Rc::unwrap_or_clone(g);
            (g.topology, background, g.values)
        }
        _ => return Ok(Value::Grid(None)),
    };
    let values = values.convert(kind);
    let background = match background.convert(kind) {
        Data::Float(v) => {
            let Data::Float(values) = values else { unreachable!() };
            topology.background = v[0];
            topology.values = values;
            return Ok(grid(topology));
        }
        Data::Int(v) => Scalar::Int(v[0]),
        Data::Bool(v) => Scalar::Bool(v[0]),
        Data::Vector(v) => Scalar::Vector(v[0]),
        _ => unreachable!(),
    };
    topology.is_sdf = false;
    Ok(Value::TypedGrid(Rc::new(TypedGrid { topology, background, values })))
}

fn store_named_grid(
    volume: Option<&mut VolumeComponent>, name: &str, value: Value, budget: &mut usize,
) -> Result<Option<VolumeComponent>> {
    use ba_fluid_gpu::vdb_writer::{IndexedGrid, IndexedValues, write_indexed_grids};
    fn float_values(g: &FloatGrid) -> IndexedValues<'_> {
        IndexedValues::Float { background: g.background, samples: &g.values, level_set: g.is_sdf }
    }
    let mut volume = volume;
    let (topology, values) = match &value {
        Value::Grid(Some(grid)) => (&**grid, float_values(grid)),
        Value::TypedGrid(grid) => {
            let values = match (grid.background, &grid.values) {
                (Scalar::Bool(background), Data::Bool(samples)) => IndexedValues::Bool { background, samples },
                (Scalar::Int(background), Data::Int(samples)) => IndexedValues::Int { background, samples },
                (Scalar::Vector(background), Data::Vector(samples)) => IndexedValues::Vector { background, samples },
                _ => unreachable!(),
            };
            (&grid.topology, values)
        }
        _ => return Ok(volume.is_none().then(|| VolumeComponent::Grids(VolumeGeo::default()))),
    };
    if !name.is_empty() && let Value::Grid(Some(grid)) = &value {
        match volume.as_deref_mut() {
            Some(VolumeComponent::Grids(grids)) => {
                grids.remove(name);
                grids.insert(name, grid.clone());
                return Ok(None);
            }
            None => {
                let mut grids = VolumeGeo::default();
                grids.insert(name, grid.clone());
                return Ok(Some(VolumeComponent::Grids(grids)));
            }
            _ => {}
        }
    }

    let mut grids = Vec::new();
    if let Some(VolumeComponent::Grids(existing)) = volume.as_deref() {
        grids.extend(existing.grids.iter().filter(|(other, _)| other != name)
            .map(|(name, grid)| (name.as_str(), &**grid, float_values(grid))));
    }
    grids.push((name, topology, values));
    let tiles: Vec<Vec<_>> = grids.iter().map(|(_, grid, _)| {
        grid.tiles.iter().map(|tile| (tile.origin, tile.extent)).collect()
    }).collect();
    for (_, grid, _) in &grids { charge(budget, grid.len())?; }
    let encoded = write_indexed_grids(grids.into_iter().zip(&tiles).map(|((name, grid, values), tiles)| {
        IndexedGrid {
            name, dims: grid.dims, origin: grid.origin_ijk, transform: grid.transform.to_cols_array().map(f64::from),
            active: &grid.active, tiles, values,
        }
    }))?;
    let bytes = match volume.as_deref_mut() {
        Some(VolumeComponent::Archive { bytes, source }) => {
            ba_manta::cache::vdb::edit_named_grid(bytes, name, Some(&encoded), simzone::volume_limit(*budget), source.is_some())?
                .context("missing edited OpenVDB archive")?
        }
        _ => encoded,
    };
    charge(budget, bytes.len().div_ceil(12))?;
    let output = VolumeComponent::Archive { bytes: bytes.into(), source: None };
    if let Some(volume) = volume {
        *volume = output;
        Ok(None)
    } else {
        Ok(Some(output))
    }
}

pub(super) fn evaluate_voxels(interp: &mut Interp<'_, '_>, transform: Mat4, coords: &[[i32; 3]], field: &Rc<Field>) -> Result<Rc<Data>> {
    evaluate_voxel_field(interp, transform, coords.iter().map(|&origin| VoxelTile { origin, extent: 1 }), field)
}

fn evaluate_voxel_field(
    interp: &mut Interp<'_, '_>, transform: Mat4, elements: impl ExactSizeIterator<Item = VoxelTile> + Clone,
    field: &Rc<Field>,
) -> Result<Rc<Data>> {
    charge(interp.remaining, elements.len())?;
    let positions = elements.clone().map(|e| {
        // The background's bbox covers the entire signed coordinate range.
        let center = if e.extent == 0 { Vec3::splat(-0.5) }
            else { Vec3::from_array(e.origin.map(|i| i as f32)) + (e.extent - 1) as f32 * 0.5 };
        transform.transform_point3(center).to_array()
    }).collect();
    let mut geo = Geo { positions, cloud: true, complete: true, ..Geo::default() };
    for (axis, name) in [".voxel_x", ".voxel_y", ".voxel_z"].into_iter().enumerate() {
        geo.set_attr(name, Domain::Point, Data::Int(elements.clone().map(|e| e.origin[axis]).collect()), Storage::Array);
    }
    geo.set_attr(".voxel_tile", Domain::Point, Data::Bool(elements.clone().map(|e| e.extent != 1).collect()), Storage::Array);
    geo.set_attr(".voxel_extent", Domain::Point, Data::Int(elements.map(|e| e.extent).collect()), Storage::Array);
    FieldEval::new(&geo, Domain::Point, interp.remaining).eval(field)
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
    fn any_grid(&mut self, frame: &Rc<Frame>, index: usize, name: &str) -> Result<Value> {
        let socket = find_input(&frame.tree.nodes[index], &[name])?;
        Ok(match self.input(frame, index, socket)? {
            value @ (Value::Grid(_) | Value::TypedGrid(_)) => value,
            _ => Value::Grid(None),
        })
    }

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
                let dims = [self.int_input(frame, index, "Resolution X")?, self.int_input(frame, index, "Resolution Y")?, self.int_input(frame, index, "Resolution Z")?];
                if dims.iter().any(|&n| n < 2) { return Ok(empty); }
                let dims = dims.map(|n| n as usize);
                let (positions, transform) = gn_volume::volume_cube_coords(min, max, dims, self.remaining)?;
                let support = Geo { positions, cloud: true, complete: true, ..Geo::default() };
                let evaluated = evaluate_field(&support, Domain::Point, &density, self.remaining)?;
                let values = match Rc::try_unwrap(evaluated) {
                    Ok(Data::Float(v)) => v,
                    Ok(_) => bail!("invalid density field"),
                    Err(data) => floats(&data)?.to_vec(),
                };
                let active = values.iter().map(|&v| (v - background).abs() > 1e-7).collect();
                volume(VolumeGeo::single("density", FloatGrid { dims, origin_ijk: [0; 3], transform, background, is_sdf: false, values, active, tiles: Vec::new() }))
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
                    match vol.volume.as_ref().unwrap() {
                        VolumeComponent::Grids(grids) => gn_volume::volume_to_mesh(grids, mode, vs, va, threshold, adaptivity, self.remaining)?,
                        VolumeComponent::Archive { bytes, source } => crate::blend_bridge::eval::stack_ops::volume_to_mesh::archive_geometry(
                            bytes, source.is_some(), mode, vs, va, threshold, adaptivity, self.remaining,
                        )?,
                    }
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
                match self.any_grid(frame, index, "Grid")? {
                    Value::Grid(Some(g)) => geometry(gn_grid_ops::grid_to_points(&g, None, &prefix, self.remaining)?),
                    Value::TypedGrid(g) => geometry(gn_grid_ops::grid_to_points(&g.topology, Some(&g.values), &prefix, self.remaining)?),
                    _ => empty,
                }
            }
            "GeometryNodeGridInfo" => {
                let (transform, background) = match self.any_grid(frame, index, "Grid")? {
                    Value::Grid(Some(g)) => (g.transform, Scalar::Float(g.background)),
                    Value::TypedGrid(g) => (g.topology.transform, g.background),
                    _ => return default_value(out),
                };
                if named(out, "Transform") { Value::Matrix(transform) }
                else { literal(background) }
            }
            "GeometryNodeGetNamedGrid" => {
                let geo = self.geo(frame, index, &["Volume"])?;
                let name = self.text(frame, index, "Name")?;
                let remove = self.optional_bool(frame, index, "Remove")?;
                let Some(geo) = geo else { return Ok(if is_geometry(out) { empty } else { no_grid }); };
                if !is_geometry(out) {
                    let Some(vol) = self.volume_component(&geo)? else { return Ok(no_grid); };
                    let value = named_grid(vol.volume.as_ref().unwrap(), &name, self.remaining)?;
                    return convert_grid(value, socket_kind(out).context("invalid named grid type")?, self.remaining);
                } else if !remove {
                    Value::Geo(Some(geo))
                } else {
                    self.edit_volume(&geo, |volume, budget| {
                        match volume {
                            Some(VolumeComponent::Grids(grids)) => { grids.remove(&name); }
                            Some(VolumeComponent::Archive { bytes, source }) => {
                                if ba_manta::cache::vdb::named_grid_has_socket(bytes, &name)?
                                    && let Some(edited) = ba_manta::cache::vdb::edit_named_grid(
                                        bytes, &name, None, simzone::volume_limit(*budget), source.is_some(),
                                    )?
                                {
                                    charge(budget, edited.len().div_ceil(12))?;
                                    *bytes = edited.into();
                                    *source = None;
                                }
                            }
                            None => {}
                        }
                        Ok(None)
                    })?
                }
            }
            "GeometryNodeStoreNamedGrid" => {
                let geo = self.geo(frame, index, &["Volume"])?;
                let name = self.text(frame, index, "Name")?;
                let new_grid = self.any_grid(frame, index, "Grid")?;
                let store = |vol: Option<&mut VolumeComponent>, budget: &mut usize| {
                    store_named_grid(vol, &name, new_grid, budget)
                };
                if let Some(geo) = geo { self.edit_volume(&geo, store)? }
                else { geometry(Geo { volume: store(None, self.remaining)?, complete: true, ..Geo::default() }) }
            }
            "GeometryNodeSampleGrid" => {
                let g = self.any_grid(frame, index, "Grid")?;
                let interp = self.optional_mode(frame, index, "Interpolation", 1)?;
                let position = self.field_or(frame, index, "Position", Field::Position)?;
                match g {
                    Value::Grid(Some(g)) => field(Field::SampleGrid(Some(g), interp, position)),
                    Value::TypedGrid(g) => Value::Field(g.sample(position, interp)),
                    _ => return default_value(out),
                }
            }
            "GeometryNodeSampleGridIndex" => {
                let g = self.any_grid(frame, index, "Grid")?;
                let coords = [self.field(frame, index, &["X"])?, self.field(frame, index, &["Y"])?, self.field(frame, index, &["Z"])?];
                match g {
                    Value::Grid(Some(g)) => field(Field::SampleGridIndex(Some(g), coords)),
                    Value::TypedGrid(g) => Value::Field(g.sample_index(coords)),
                    _ => return default_value(out),
                }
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
                match self.any_grid(frame, index, "Grid")? {
                    Value::Grid(Some(mut g)) => {
                        if valid && g.transform != transform {
                            charge(self.remaining, g.len())?;
                            Rc::make_mut(&mut g).transform = transform;
                        }
                        Value::Grid(Some(g))
                    }
                    Value::TypedGrid(mut g) => {
                        if valid && g.topology.transform != transform {
                            charge(self.remaining, g.topology.active.len())?;
                            Rc::make_mut(&mut g).topology.transform = transform;
                        }
                        Value::TypedGrid(g)
                    }
                    _ => no_grid,
                }
            }
            "GeometryNodeSetGridBackground" => {
                let g = self.any_grid(frame, index, "Grid")?;
                if matches!(g, Value::Grid(None)) { return Ok(no_grid); }
                let f = self.field(frame, index, &["Background"])?;
                let background = self.constant(&f)?;
                let update = self.optional_bool(frame, index, "Update Inactive")?;
                match (g, background) {
                    (Value::Grid(Some(g)), Scalar::Float(b)) => {
                        if g.background == b && !update { return Ok(Value::Grid(Some(g))); }
                        charge(self.remaining, g.len())?;
                        grid(gn_volume::set_grid_background(&g, b, update))
                    }
                    (Value::TypedGrid(mut g), b) => {
                        charge(self.remaining, g.topology.active.len())?;
                        Rc::make_mut(&mut g).set_background(b, update);
                        Value::TypedGrid(g)
                    }
                    _ => no_grid,
                }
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
            _ => return self.grid_operation(frame, index, out),
        })
    }

    fn grid_operation(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let id = node.idname.as_str();
        let no_grid = Value::Grid(None);
        if id == "GeometryNodeCubeGridTopology" {
            let min = self.vector_input(frame, index, "Bounds Min")?;
            let max = self.vector_input(frame, index, "Bounds Max")?;
            let dims = self.grid_ijk(frame, index, ["Resolution X", "Resolution Y", "Resolution Z"])?;
            if min.cmpge(max).any() || dims.iter().any(|&d| d <= 0) { return Ok(no_grid); }
            let lo = self.grid_ijk(frame, index, ["Min X", "Min Y", "Min Z"])?;
            let hi = std::array::from_fn(|i| lo[i].saturating_add(dims[i] - 1));
            let scale = (max - min) / Vec3::from_array(dims.map(|v| v as f32));
            let translation = min - scale * Vec3::from_array(lo.map(|v| v as f32));
            let mut topology = gn_grid_ops::allocate(Mat4::from_scale_rotation_translation(scale, Quat::IDENTITY, translation), 0.0, lo, hi, self.remaining)?;
            let n = topology.active.len();
            topology.values = Vec::new();
            topology.active.fill(true);
            return Ok(Value::TypedGrid(Rc::new(TypedGrid { topology, values: Data::Bool(vec![true; n]), background: Scalar::Bool(false) })));
        }
        if id == "GeometryNodeFieldToGrid" {
            let topo = self.any_grid(frame, index, "Topology")?;
            let topology = match &topo {
                Value::Grid(Some(g)) => g,
                Value::TypedGrid(g) => &g.topology,
                _ => return Ok(no_grid),
            };
            let Some(suffix) = out.identifier.strip_prefix("Grid_") else { return Ok(no_grid); };
            let input = find_input(node, &[&format!("Field_{suffix}")])?;
            let value = self.field(frame, index, &[&input.identifier])?;
            let elements = gn_grid_ops::grid_elements(topology, true, self.remaining)?;
            let data = evaluate_voxel_field(self, topology.transform, elements.iter().copied(), &value)?;
            let background = if self.is_const(&value) { self.constant(&value)? } else {
                let sample = evaluate_voxel_field(self, topology.transform,
                    std::iter::once(VoxelTile { origin: [i32::MIN; 3], extent: 0 }), &value)?;
                match &*sample {
                    Data::Float(v) => Scalar::Float(v[0]), Data::Int(v) => Scalar::Int(v[0]),
                    Data::Bool(v) => Scalar::Bool(v[0]), Data::Vector(v) => Scalar::Vector(v[0]),
                    _ => return Ok(no_grid),
                }
            };
            return gn_grid_ops::grid_from_rows(topology, background, &elements, &data, self.remaining);
        }
        if id == "GeometryNodeGridTopologyBoolean" {
            let mut first = self.any_grid(frame, index, "Grid 1")?;
            let socket = find_input(node, &["Grid 2"])?;
            let op = self.int_input(frame, index, "Operation")?;
            if let Some(links) = frame.tree.links_to.get(&socket.old) {
                for link in links {
                    let from = frame.tree.by_old[&link.from_node];
                    let operand = self.output(frame, from, link.from_socket)?;
                    if let Value::Grid(None) = operand { continue; }
                    if let Value::Grid(None) = first { first = operand; }
                    else { first = gn_grid_ops::topology_boolean(first, operand, op, self.remaining)?; }
                }
            }
            return Ok(first);
        }
        let source = self.any_grid(frame, index, "Grid")?;
        if matches!(source, Value::Grid(None)) {
            return if id == "GeometryNodeGridSolvePoisson" { default_value(out) } else { Ok(no_grid) };
        }
        match (id, source) {
            ("GeometryNodeGridSolvePoisson", Value::Grid(Some(g))) => self.solve_poisson(frame, index, &g, out),
            ("GeometryNodeGridGradient" | "GeometryNodeGridLaplacian", Value::Grid(Some(g))) =>
                gn_grid_ops::derivative(&g, id == "GeometryNodeGridGradient", self.remaining),
            ("GeometryNodeGridDivergence" | "GeometryNodeGridCurl", Value::TypedGrid(g)) =>
                gn_grid_ops::vector_derivative(&g, id == "GeometryNodeGridCurl", self.remaining),
            ("GeometryNodeGridMean" | "GeometryNodeGridMedian", source) => {
                let width = self.int_input(frame, index, "Width")?.max(0);
                let iterations = self.int_input(frame, index, "Iterations")?.max(0);
                if width == 0 || iterations == 0 { return Ok(source); }
                gn_grid_ops::filter_value(source, width, iterations, id == "GeometryNodeGridMedian", self.remaining)
            }
            ("GeometryNodeGridClip", source) => {
                let lo = self.grid_ijk(frame, index, ["Min X", "Min Y", "Min Z"])?;
                let hi = self.grid_ijk(frame, index, ["Max X", "Max Y", "Max Z"])?;
                gn_grid_ops::map_topology(source, |g| gn_grid_ops::clip(g, lo, hi, self.remaining))
            }
            ("GeometryNodeGridDilateAndErode", source) => {
                let steps = self.int_input(frame, index, "Steps")?;
                if steps == 0 { return Ok(source); }
                let connectivity = self.int_input(frame, index, "Connectivity")?;
                let tiles = self.int_input(frame, index, "Tiles")?;
                gn_grid_ops::map_topology(source, |g| gn_grid_ops::morphology(g, steps, connectivity, tiles, self.remaining))
            }
            ("GeometryNodeGridDeactivateVoxels", source) => {
                let selection = self.field(frame, index, &["Selection"])?;
                let all = if self.is_const(&selection) {
                    if self.constant(&selection)? != Scalar::Bool(true) { return Ok(source); }
                    true
                } else { false };
                gn_grid_ops::map_topology(source, |g| {
                    if all {
                        return gn_grid_ops::allocate(g.transform, g.background, [0; 3], [-1; 3], self.remaining);
                    }
                    let rows = gn_grid_ops::grid_elements(g, true, self.remaining)?;
                    let values = evaluate_voxel_field(self, g.transform, rows.iter().copied(), &selection)?;
                    charge(self.remaining, g.len())?;
                    let mut out = g.clone();
                    let mut removed = HashSet::new();
                    for (row, &select) in rows.into_iter().zip(bools(&values)?) {
                        if !select { continue; }
                        if row.extent > 1 { removed.insert(row); }
                        for p in row.coords() { out.active[voxel_index(g, p).unwrap()] = false; }
                    }
                    out.tiles.retain(|t| !removed.contains(t));
                    Ok(out)
                })
            }
            ("GeometryNodeGridPrune", source) => {
                let mode = self.int_input(frame, index, "Mode")?;
                let threshold = if mode == 1 && node.input("Threshold").is_some() {
                    let field = self.field(frame, index, &["Threshold"])?;
                    self.constant(&field)?
                } else { Scalar::Float(0.0) };
                gn_grid_ops::prune(source, mode, threshold, self.remaining)
            }
            ("GeometryNodeGridVoxelize", source) => match source {
                Value::Grid(Some(mut g)) if !g.tiles.is_empty() => {
                    charge(self.remaining, g.len())?;
                    Rc::make_mut(&mut g).tiles.clear();
                    Ok(Value::Grid(Some(g)))
                }
                Value::TypedGrid(mut g) if !g.topology.tiles.is_empty() => {
                    charge(self.remaining, g.topology.len())?;
                    Rc::make_mut(&mut g).topology.tiles.clear();
                    Ok(Value::TypedGrid(g))
                }
                grid => Ok(grid),
            },
            ("GeometryNodeGridAdvect", source) => {
                let Value::TypedGrid(velocity) = self.any_grid(frame, index, "Velocity")? else { return Ok(source); };
                let time = self.float_input(frame, index, "Time Step")?;
                let scheme = self.int_input(frame, index, "Integration Scheme")?;
                let limiter = self.int_input(frame, index, "Limiter")?;
                gn_grid_ops::advect(source, &velocity, time, scheme, limiter, self.remaining)
            }
            _ => Ok(no_grid),
        }
    }

    fn grid_ijk(&mut self, frame: &Rc<Frame>, index: usize, names: [&str; 3]) -> Result<[i32; 3]> {
        Ok([self.int_input(frame, index, names[0])?, self.int_input(frame, index, names[1])?, self.int_input(frame, index, names[2])?])
    }

    fn edit_volume(&mut self, geo: &Rc<Geo>, f: impl FnOnce(Option<&mut VolumeComponent>, &mut usize) -> Result<Option<VolumeComponent>>) -> Result<Value> {
        let mut result = self.copy(geo)?;
        if let Some(vol) = &mut result.volume { f(Some(vol), self.remaining)?; }
        else if let Some(component) = result.components.iter_mut().find(|c| c.volume.is_some()) {
            f(Rc::make_mut(component).volume.as_mut(), self.remaining)?;
        } else if let Some(vol) = f(None, self.remaining)? {
            if simzone_components::has_component(geo) {
                result.components.push(Rc::new(Geo { volume: Some(vol), complete: true, ..Geo::default() }));
            } else {
                result.volume = Some(vol);
            }
        }
        Ok(geometry(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_grid_edit_keeps_typed_samples_and_unrelated_openvdb_grids() -> Result<()> {
        use ba_manta::cache::vdb::{DecodedGrid, named_grid as decode};
        let bytes: std::sync::Arc<[u8]> = std::sync::Arc::from(&include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../ba-manta/src/cache/vdb/testdata/mixed.vdb"
        ))[..]);
        let mut volume = VolumeComponent::Archive { bytes, source: None };
        let budget = &mut 100_000;
        let Value::TypedGrid(sample) = named_grid(&volume, "material", budget)? else { panic!("expected integer grid") };
        assert_eq!(sample.at([-8, 8, 0]), Scalar::Int(16_777_217));
        assert_eq!(sample.at([-6, 8, 0]), Scalar::Int(-2_147_483_647));
        assert_eq!(sample.at([1, 0, 0]), Scalar::Int(-42));
        let grid = TypedGrid {
            topology: FloatGrid {
                dims: [8; 3], origin_ijk: [0; 3], transform: Mat4::from_translation(Vec3::X),
                background: 0.0, is_sdf: false, values: Vec::new(), active: vec![true; 512],
                tiles: vec![VoxelTile { origin: [0; 3], extent: 8 }],
            },
            background: Scalar::Int(5),
            values: Data::Int(vec![i32::MIN; 512]),
        };
        store_named_grid(Some(&mut volume), "material", Value::TypedGrid(Rc::new(grid)), budget)?;
        volume.transform(Mat4::from_translation(Vec3::Y), budget)?;
        let Value::TypedGrid(sample) = named_grid(&volume, "material", budget)? else { panic!("expected stored integer grid") };
        assert_eq!(sample.at([3, 2, 1]), Scalar::Int(i32::MIN));
        assert_eq!(sample.at([8, 2, 1]), Scalar::Int(5));
        assert_eq!(sample.topology.tiles, [VoxelTile { origin: [0; 3], extent: 8 }]);
        assert_eq!(sample.topology.transform.transform_point3(Vec3::ZERO), Vec3::X + Vec3::Y);
        assert_eq!(volume.grid_names()?, ["density", "velocity", "marked", "mask", "material_alias", "tiles", "material"]);
        let Value::TypedGrid(instance) = named_grid(&volume, "material_alias", budget)? else { panic!("expected stored alias") };
        assert_eq!(instance.at([-8, 8, 0]), Scalar::Int(16_777_217));
        assert_eq!(instance.topology.transform.transform_point3(Vec3::ZERO), Vec3::new(1.0, 0.0, 0.5));
        let VolumeComponent::Archive { bytes, .. } = volume else { unreachable!() };
        let Some(DecodedGrid::Bool(marked)) = decode(&bytes, "marked", 1000)? else { panic!("expected original bool grid") };
        assert_eq!(marked.values, [false, true, true]);
        assert_eq!(marked.active, [true, false, true]);
        let Some(DecodedGrid::Mask(mask)) = decode(&bytes, "mask", 1000)? else { panic!("expected original mask grid") };
        assert_eq!(mask.active, [true, false, true]);
        Ok(())
    }
}
