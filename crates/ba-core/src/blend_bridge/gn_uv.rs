use super::*;
use crate::bmesh::uv::{self, Chart, PackIsland, PackParams, Rotation, Shape, Topology, UnwrapMethod, UnwrapOptions};
use glam::DVec2;

pub(super) struct UVField {
    selection: Rc<Field>,
    params: PackParams,
    input: UVInput,
}

enum UVInput {
    Unwrap { seam: Rc<Field>, method: UnwrapMethod, options: UnwrapOptions<'static> },
    Pack(Rc<Field>),
}

impl UVField {
    pub(super) fn children(&self) -> Vec<&Rc<Field>> {
        vec![&self.selection, match &self.input {
            UVInput::Unwrap { seam, .. } => seam,
            UVInput::Pack(uv) => uv,
        }]
    }
}

impl Interp<'_, '_> {
    pub(super) fn uv_node(&mut self, frame: &Rc<Frame>, index: usize) -> Result<Value> {
        let selection = self.field(frame, index, &["Selection"])?;
        let margin = self.float_input(frame, index, "Margin")?;
        let method = self.int_input(frame, index, "Method")?;
        let mut params = PackParams { margin, rotation: Rotation::Any, ..Default::default() };
        let input = if frame.tree.nodes[index].idname == "GeometryNodeUVUnwrap" {
            let method = match method {
                1 => UnwrapMethod::Conformal,
                2 => UnwrapMethod::MinimumStretch,
                _ => UnwrapMethod::AngleBased,
            };
            let (iterations, no_flip) = if matches!(method, UnwrapMethod::MinimumStretch) {
                (self.int_input(frame, index, "Iterations")?.max(0) as usize,
                 self.bool_input(frame, index, "No Flip")?)
            } else { (0, false) };
            UVInput::Unwrap {
                seam: self.field(frame, index, &["Seam"])?,
                method,
                options: UnwrapOptions {
                    fill_holes: self.bool_input(frame, index, "Fill Holes")?,
                    original_bounds: false, preserve_pins: false, selected: &[],
                    iterations, no_flip, weights: &[], weight_factor: 0.,
                },
            }
        } else {
            params.shape = match method {
                1 => Shape::Convex,
                2 => Shape::Concave,
                _ => Shape::Aabb,
            };
            if !self.bool_input(frame, index, "Rotate")? {
                params.rotation = Rotation::None;
            }
            let bottom = self.vector_input(frame, index, "Bottom Left")?.truncate();
            let extent = self.vector_input(frame, index, "Top Right")?.truncate() - bottom;
            if extent.x > 0. && extent.y > 0. {
                params.udim_base_offset = bottom;
                params.target_extent = extent.y;
                params.target_aspect_y = extent.x / extent.y;
            }
            UVInput::Pack(self.field(frame, index, &["UV"])?)
        };
        Ok(Value::Field(Rc::new(Field::UV(UVField { selection, params, input }))))
    }
}

impl FieldEval<'_> {
    pub(super) fn uv_values(&mut self, field: &UVField) -> Result<Data> {
        let geo = self.geo;
        if geo.corner_verts.is_empty() || geo.instance_proxy || geo.curves.is_some() {
            return Ok(Data::zeros(Kind::Vector, self.len()));
        }
        ensure!(self.domain_depth < 64, "geometry field domain nesting limit");
        let mut evaluate = |domain, field: &Rc<Field>| {
            let mut source = FieldEval::new(geo, domain, self.budget);
            source.domain_depth = self.domain_depth + 1;
            source.eval(field)
        };
        let selected = evaluate(Domain::Face, &field.selection)?;
        let selected = bools(&selected)?;
        if !selected.iter().any(|v| *v) {
            return Ok(Data::zeros(Kind::Vector, self.len()));
        }
        let seam_field = match &field.input {
            UVInput::Unwrap { seam, .. } => Some(evaluate(Domain::Edge, seam)?),
            UVInput::Pack(_) => None,
        };
        let seams;
        let seams = if let Some(values) = &seam_field {
            bools(values)?
        } else {
            seams = vec![false; geo.edges.len()];
            &seams
        };
        let input = match &field.input {
            UVInput::Unwrap { .. } => None,
            UVInput::Pack(field) => Some(evaluate(Domain::Corner, field)?),
        };
        let input = input.as_deref().map(vectors).transpose()?;
        self.hold(geo.corner_verts.len().saturating_mul(5).saturating_add(geo.edges.len()))?;
        let topology = Topology::from_columns(&geo.positions, &geo.face_offsets, &geo.corner_verts,
            &geo.corner_edges, selected, seams)?;
        let mut coords = if let Some(input) = input {
            input.iter().map(|uv| DVec2::new(uv[0].into(), uv[1].into())).collect()
        } else {
            vec![DVec2::ZERO; geo.corner_verts.len()]
        };
        let charts = match &field.input {
            UVInput::Unwrap { method, options, .. } => {
                let pins = vec![false; coords.len()];
                let options = UnwrapOptions { ..*options };
                uv::unwrap_with_options(&topology, &mut coords, &pins, *method, options).0
            }
            UVInput::Pack(_) => topology.charts(&coords),
        };
        pack_uv(&topology, &charts, &mut coords, &field.params);
        let values = Data::Vector(coords.into_iter().enumerate().map(|(index, uv)| {
            [uv.x as f32, uv.y as f32, input.map_or(0., |values| values[index][2])]
        }).collect());
        if self.domain == Domain::Corner { return Ok(values); }
        for n in geo.adapt_work(Domain::Corner, self.domain) { self.hold(n)?; }
        geo.adapt(&values, Domain::Corner, self.domain)
    }
}

fn pack_uv(topology: &Topology<'_>, charts: &[Chart], uv: &mut [DVec2], params: &PackParams) {
    let mut islands = Vec::with_capacity(charts.len());
    let mut triangles = Vec::new();
    for chart in charts {
        let mut island = PackIsland::new(1., false);
        for &face in chart {
            topology.triangles(face, &mut triangles);
            for &[a, b, c] in &triangles {
                island.add_triangle(uv[a].as_vec2(), uv[b].as_vec2(), uv[c].as_vec2());
            }
        }
        islands.push(island);
    }
    let scale = uv::pack_islands(&mut islands, params);
    for (chart, island) in charts.iter().zip(islands) {
        let transform = island.transform(scale, params, params.udim_base_offset);
        for l in topology.corners(chart) {
            uv[l] = transform.apply(uv[l].as_vec2()).as_dvec2();
        }
    }
}
