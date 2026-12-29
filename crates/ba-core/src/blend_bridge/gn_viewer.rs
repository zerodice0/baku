//! Evaluate only the selected Viewer inputs, retaining the modifier prefix and
//! the group call frame. Serialize only the requested spreadsheet cells.
use super::{geometry_input, gn_drivers::ModifierInputs, is_geometry, mesh_nodes::{Data, Domain, Geo},
    modifier_group, simzone_realize, Field, Input, NodesContext, Value};
use anyhow::{Context, Result, ensure};
use ba_blend::Blend;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::{cell::RefCell, ops::Range, rc::Rc};

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub(crate) enum Modifier { Name(String), PersistentUid(i32) }

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Path {
    pub modifier: Modifier,
    pub groups: Vec<i64>,
    pub viewer: i64,
    pub item: Option<i64>,
    #[serde(default)]
    editor: bool,
    #[serde(default)]
    pub page: Page,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
pub(crate) struct Page {
    #[serde(default)]
    start: usize,
    end: Option<usize>,
    component: Option<String>,
    domain: Option<String>,
    columns: Option<Vec<String>>,
    #[serde(default)]
    bundle: Vec<String>,
    #[serde(default)]
    geometry_bundle: Vec<String>,
    #[serde(default)]
    geometry_is_bundle: bool,
    #[serde(default)]
    geometry_closure: i8,
    #[serde(default)]
    closure: i8,
    #[serde(default)]
    zones: Vec<Vec<Json>>,
    #[serde(default)]
    filters: Vec<Filter>,
}

/// An enabled spreadsheet row filter on the requested component and domain.
#[derive(Clone, PartialEq, Eq, Deserialize)]
struct Filter {
    column: String,
    operation: String,
    threshold: Json,
    value: Json,
}

/// Which rows the component tables serialize: the requested page, a pass that only evaluates the
/// filter columns, or the page of the rows that pass.
enum Select {
    All,
    Scan(Option<Vec<bool>>),
    Rows(Vec<usize>),
}

impl Filter {
    /// Blender's `apply_row_filter` comparisons; `numeric` columns compare `EQUAL` within the threshold.
    fn matches(&self, value: &Json, numeric: bool) -> bool {
        let threshold = self.threshold.as_f64().unwrap_or(0.0);
        let compare = |a: &Json, b: &Json| match (a.as_f64(), b.as_f64()) {
            (Some(a), Some(b)) => match self.operation.as_str() { "GREATER" => a > b, "LESS" => a < b, _ => a == b },
            _ => a == b,
        };
        match value {
            Json::Array(values) => {
                let Some(expected) = self.value.as_array().filter(|e| e.len() == values.len()) else { return false; };
                if self.operation == "EQUAL" && numeric {
                    values.iter().zip(expected).map(|(a, b)| (a.as_f64().unwrap_or(f64::NAN) - b.as_f64().unwrap_or(f64::NAN)).powi(2))
                        .sum::<f64>() <= threshold * threshold
                } else {
                    values.iter().zip(expected).all(|(a, b)| compare(a, b))
                }
            }
            Json::Bool(_) | Json::String(_) => *value == self.value,
            _ if self.operation == "EQUAL" && numeric => matches!((value.as_f64(), self.value.as_f64()),
                (Some(a), Some(b)) if (a - b).abs() <= threshold),
            _ => compare(value, &self.value),
        }
    }
}

pub(in crate::blend_bridge) struct Capture {
    geo: Option<Rc<Geo>>,
    field: Option<Value>,
    table: Option<(Value,i8)>,
    domain: i64,
    items: Vec<EditorItem>,
}

struct EditorItem {
    identifier: String,
    name: String,
    socket_type: String,
    value: Value,
    id_name: Option<String>,
}

struct Cache {
    generation: u64,
    owner: u64,
    path: Path,
    capture: Rc<Capture>,
}

thread_local! {
    // Retain only the most recently used capture on this evaluation thread.
    static LAST: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

pub(in crate::blend_bridge) fn page(
    generation: u64, owner: u64, mut path: Path, evaluate: impl FnOnce(Path) -> Result<Capture>,
) -> Result<Json> {
    let page = Page {
        start:std::mem::take(&mut path.page.start),end:path.page.end.take(),component:path.page.component.take(),
        domain:path.page.domain.take(),columns:path.page.columns.take(),filters:std::mem::take(&mut path.page.filters),
        ..Page::default()
    };
    let editor = path.editor;
    let capture = LAST.with(|last| last.borrow().as_ref()
        .filter(|cached| cached.generation == generation && cached.owner == owner && cached.path == path)
        .map(|cached| cached.capture.clone()));
    let capture = if let Some(capture) = capture { capture } else {
        LAST.with(|last| last.borrow_mut().take());
        let capture = Rc::new(evaluate(path.clone())?);
        LAST.with(|last| *last.borrow_mut() = Some(Cache { generation, owner, path, capture: capture.clone() }));
        capture
    };
    let mut remaining = 64_000_000;
    if editor {
        editor_json(&capture,&page,&mut remaining)
    } else {
        let mut select = Select::All;
        if !page.filters.is_empty() {
            let mut scan = Select::Scan(None);
            geometry_json(capture.geo.as_deref(),&page,capture.field.as_ref(),capture.domain,&mut remaining,&mut scan)?;
            if let Select::Scan(Some(mask)) = scan {
                select = Select::Rows(mask.iter().enumerate().filter_map(|(i,&keep)| keep.then_some(i)).collect());
            }
        }
        let mut geometry = geometry_json(capture.geo.as_deref(),&page,capture.field.as_ref(),capture.domain,&mut remaining,&mut select)?;
        if let Some((value,closure)) = &capture.table {
            geometry["value"] = value_table(value,*closure,&page)?;
        }
        Ok(geometry)
    }
}

pub(in crate::blend_bridge) struct Request {
    pub owner: u64,
    pub modifier: u64,
    pub path: Path,
}

struct Table<'a> {
    page: &'a Page,
    component: &'static str,
    select: &'a mut Select,
    domains: serde_json::Map<String, Json>,
    columns: Vec<Json>,
}

impl<'a> Table<'a> {
    fn new(page: &'a Page, component: &'static str, select: &'a mut Select) -> Self {
        Self { page, component, select, domains: Default::default(), columns: Vec::new() }
    }
    fn shows(&self, domain: &str) -> bool {
        !self.page.component.as_deref().is_some_and(|x| !x.eq_ignore_ascii_case(self.component)) &&
            !self.page.domain.as_deref().is_some_and(|x| !x.eq_ignore_ascii_case(domain))
    }
    /// The rows of column `name` a producer has to evaluate.
    fn range(&self, domain: &str, name: &str, len: usize) -> Range<usize> {
        if !self.shows(domain) { return 0..0; }
        let requested = self.page.columns.as_ref().is_none_or(|names| names.iter().any(|x| x == name));
        match &*self.select {
            Select::Scan(_) => return if self.page.filters.iter().any(|f| f.column == name) { 0..len } else { 0..0 },
            Select::Rows(_) => return if requested { 0..len } else { 0..0 },
            Select::All if !requested => return 0..0,
            Select::All => {}
        }
        let start = self.page.start.min(len);
        let end = self.page.end.unwrap_or(start.saturating_add(256)).min(len).min(start.saturating_add(4096));
        start..end.max(start)
    }
    fn page_rows<'r>(page: &Page, rows: &'r [usize]) -> &'r [usize] {
        let start = page.start.min(rows.len());
        let end = page.end.unwrap_or(start.saturating_add(256)).min(rows.len()).min(start.saturating_add(4096));
        &rows[start..end.max(start)]
    }
    fn add(&mut self, name: &str, domain: &str, ty: &str, len: usize, mut f: impl FnMut(Range<usize>) -> Json) {
        let range = self.range(domain, name, len);
        let shown = self.shows(domain);
        if let Select::Scan(mask) = &mut *self.select {
            if range.is_empty() || matches!(ty, "FLOAT4X4") { return; }
            let numeric = ty.starts_with("FLOAT") || ty.ends_with("COLOR") || ty == "QUATERNION";
            let mask = mask.get_or_insert_with(|| vec![true; len]);
            for filter in self.page.filters.iter().filter(|f| f.column == name) {
                for start in (0..len.min(mask.len())).step_by(4096) {
                    let end = (start + 4096).min(len).min(mask.len());
                    let values = f(start..end);
                    for (keep, value) in mask[start..end].iter_mut().zip(values.as_array().into_iter().flatten()) {
                        *keep = *keep && filter.matches(value, numeric);
                    }
                }
            }
            return;
        }
        let data = match &*self.select {
            Select::Rows(rows) if shown && !range.is_empty() => {
                let mut out = Vec::new();
                // Producers take ranges: serialize each run of consecutive surviving rows.
                for run in Self::page_rows(self.page, rows).chunk_by(|a, b| a + 1 == *b) {
                    if let Json::Array(values) = f(run[0]..run[run.len() - 1] + 1) { out.extend(values); }
                }
                Json::Array(out)
            }
            _ if range.is_empty() => json!([]),
            _ => f(range),
        };
        self.columns.push(json!({"name":name, "domain":domain, "data_type":ty, "length":len, "data":data}));
    }
    fn slice<T: Serialize>(&mut self, name: &str, domain: &str, ty: &str, data: &[T]) {
        self.add(name,domain,ty,data.len(), |range| json!(&data[range]));
    }
    fn data(&mut self, name: &str, domain: &str, data: &Data) {
        match data {
            Data::Bool(v) => self.slice(name,domain,"BOOLEAN",v),
            Data::Int(v) => self.slice(name,domain,"INT",v),
            Data::Float(v) => self.slice(name,domain,"FLOAT",v),
            Data::Vector(v) => self.slice(name,domain,"FLOAT_VECTOR",v),
            Data::Matrix(v) => self.add(name,domain,"FLOAT4X4",v.len(), |range|
                json!(v[range].iter().map(|m| m.to_cols_array_2d()).collect::<Vec<_>>())),
        }
    }
    fn length(&mut self, domain: &str, length: usize) { self.domains.insert(domain.into(), json!(length)); }
    fn finish(self) -> Json {
        let length = self.page.domain.as_ref().and_then(|domain| self.domains.get(&domain.to_uppercase())).and_then(Json::as_u64)
            .or_else(|| self.domains.values().next().and_then(Json::as_u64)).unwrap_or(0);
        let mut table = json!({"length": length, "domains":self.domains, "attributes":self.columns});
        if let Select::Rows(rows) = &*self.select
            && self.page.component.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(self.component))
        {
            table["matched"] = json!(rows.len());
            table["rows"] = json!(Self::page_rows(self.page, rows));
        }
        table
    }
}

fn domain_name(domain: Domain, component: &str) -> &'static str {
    match domain {
        Domain::Point if component == "instances" => "INSTANCE",
        Domain::Point if component == "grease_pencil" => "LAYER",
        Domain::Point => "POINT",
        Domain::Edge => "EDGE",
        Domain::Face if component == "curves" => "CURVE",
        Domain::Face => "FACE",
        Domain::Corner => "CORNER",
    }
}

fn display_name(name: &str) -> &str {
    name.strip_prefix(".ba_uv.").or_else(|| name.strip_prefix(".ba_f2.")).unwrap_or(name)
}

fn attr_domain(geo: &Geo, value: &Value) -> Domain {
    if let Value::Field(field) = value {
        if let Field::Attribute(name, _) = &**field && let Some(attr) = geo.attr(name) { return attr.domain; }
        if let Field::DomainField {domain:Some(domain), ..} = &**field { return *domain; }
    }
    Domain::Point
}

fn viewer_field(table: &mut Table<'_>, geo: &Geo, domain: Domain, value: &Value, remaining: &mut usize) -> Result<()> {
    let len = geo.domain_size(domain);
    let domain_name = domain_name(domain, table.component);
    let range = table.range(domain_name, ".viewer", len);
    match value {
        Value::Field(field) => {
            use super::mesh_nodes::Kind;
            let data_type = match field.kind() {
                Kind::Bool => "BOOLEAN", Kind::Int => "INT", Kind::Float => "FLOAT", Kind::Vector => "FLOAT_VECTOR", Kind::Matrix => "FLOAT4X4",
            };
            if let Field::Color(rgb, alpha) = &**field {
                let mut data = Vec::new();
                if !range.is_empty() {
                    let rgb = super::evaluate_field(geo, domain, rgb, remaining)?;
                    let alpha = super::evaluate_field(geo, domain, alpha, remaining)?;
                    if let (Data::Vector(rgb), Data::Float(alpha)) = (&*rgb, &*alpha) {
                        data = range.clone().map(|i| [rgb[i][0],rgb[i][1],rgb[i][2],alpha[i]]).collect();
                    }
                }
                table.add(".viewer",domain_name,"FLOAT_COLOR",len, |rows| json!(data.get(
                    rows.start.saturating_sub(range.start)..rows.end.saturating_sub(range.start)).unwrap_or_default()));
            } else if range.is_empty() {
                table.add(".viewer",domain_name,data_type,len, |_| json!([]));
            } else if let Field::Const(value) = &**field {
                table.add(".viewer",domain_name,data_type,len,|range| match value {
                    super::Scalar::Bool(v) => json!(vec![*v;range.len()]),
                    super::Scalar::Int(v) => json!(vec![*v;range.len()]),
                    super::Scalar::Float(v) => json!(vec![*v;range.len()]),
                    super::Scalar::Vector(v) => json!(vec![*v;range.len()]),
                });
            } else if matches!(&**field,Field::Index) {
                table.add(".viewer",domain_name,data_type,len,|range| json!(range.collect::<Vec<_>>()));
            } else if domain == Domain::Point && matches!(&**field,Field::Position) {
                table.slice(".viewer",domain_name,data_type,&geo.positions);
            } else if let Field::Attribute(name,kind) = &**field
                && let Some(attr) = geo.attr(name).filter(|attr| attr.domain == domain && attr.data.kind() == *kind)
            {
                table.data(".viewer",domain_name,&attr.data);
            } else {
                let data = super::evaluate_field(geo, domain, field, remaining)?;
                table.data(".viewer",domain_name,&data);
            }
        }
        Value::Color(color) => table.add(".viewer",domain_name,"FLOAT_COLOR",len, |range| json!(vec![*color;range.len()])),
        Value::Rotation(rotation) => {
            let [x,y,z,w] = rotation.to_array();
            table.add(".viewer",domain_name,"QUATERNION",len, |range| json!(vec![[w,x,y,z];range.len()]));
        }
        Value::Matrix(matrix) => table.add(".viewer",domain_name,"FLOAT4X4",len, |range| json!(vec![matrix.to_cols_array_2d();range.len()])),
        _ => (),
    }
    Ok(())
}

fn component_json(geo: &Geo, kind: &'static str, page: &Page, field: Option<&Value>, domain: i64, remaining: &mut usize,
    select: &mut Select) -> Result<Json>
{
    let mut table = Table::new(page, kind, select);
    let domains: &[Domain] = match kind {
        "mesh" => &[Domain::Point,Domain::Edge,Domain::Face,Domain::Corner],
        "curves" => &[Domain::Point,Domain::Face],
        _ => &[Domain::Point],
    };
    for &d in domains { table.length(domain_name(d,kind),geo.domain_size(d)); }
    table.slice("position", "POINT", "FLOAT_VECTOR", &geo.positions);
    for attr in &geo.attrs {
        if attr.name == "position" || attr.name == ".viewer" && field.is_some() || attr.name.starts_with(".ba_col_a.") { continue; }
        let domain = domain_name(attr.domain, kind);
        if let Some(name) = attr.name.strip_prefix(".ba_col_rgb.") && let Data::Vector(rgb) = &attr.data {
            let alpha = geo.attr(&format!(".ba_col_a.{name}")).and_then(|attr| match &attr.data { Data::Float(a) => Some(a), _ => None });
            table.add(name,domain,"FLOAT_COLOR",rgb.len(), |range| json!(range.map(|i|
                [rgb[i][0],rgb[i][1],rgb[i][2],alpha.and_then(|a| a.get(i).copied()).unwrap_or(1.0)]).collect::<Vec<_>>()));
        } else if attr.name.starts_with(".ba_uv.") || attr.name.starts_with(".ba_f2.") {
            if let Data::Vector(data) = &attr.data {
                table.add(display_name(&attr.name),domain,"FLOAT2",data.len(), |range| json!(data[range].iter().map(|v| [v[0],v[1]]).collect::<Vec<_>>()));
            }
        } else if !attr.name.starts_with(".ba_") { table.data(&attr.name,domain,&attr.data); }
    }
    if kind == "mesh" {
        table.slice(".edge_verts", "EDGE", "INT32_2D", &geo.edges);
        table.slice(".corner_vert", "CORNER", "INT", &geo.corner_verts);
        table.slice(".corner_edge", "CORNER", "INT", &geo.corner_edges);
    }
    if let Some(field) = field {
        let used = match domain { -1 => Some(attr_domain(geo,field)), 0 => Some(Domain::Point), 1 => Some(Domain::Edge),
            2 if kind == "mesh" => Some(Domain::Face), 3 => Some(Domain::Corner), 4 if kind == "curves" => Some(Domain::Face), _ => None };
        if let Some(used) = used.filter(|d| domains.contains(d)) { viewer_field(&mut table,geo,used,field,remaining)?; }
    }
    Ok(table.finish())
}

fn geometry_json(geo: Option<&Geo>, page: &Page, field: Option<&Value>, domain: i64, remaining: &mut usize,
    select: &mut Select) -> Result<Json>
{
    let mut result = json!({"mesh":null,"curves":null,"pointcloud":null,"volume":null,"grease_pencil":null,"instances":null});
    let Some(root) = geo else { return Ok(result); };
    for geo in std::iter::once(root).chain(root.components.iter().map(Rc::as_ref)) {
        let kind = if geo.curves.is_some() { Some("curves") } else if geo.cloud { Some("pointcloud") }
            else if !geo.positions.is_empty() || !geo.edges.is_empty() || !geo.corner_verts.is_empty() { Some("mesh") } else { None };
        if let Some(kind) = kind { result[kind] = component_json(geo,kind,page,field,domain,remaining,select)?; }
        if let Some(instances) = &geo.instances {
            let mut table = Table::new(page,"instances",select);
            table.length("INSTANCE",instances.transforms.len());
            table.add("position","INSTANCE","FLOAT_VECTOR",instances.transforms.len(), |range| json!(instances.transforms[range]
                .iter().map(|m| m.w_axis.truncate().to_array()).collect::<Vec<_>>()));
            table.slice(".reference_index","INSTANCE","INT",&instances.handles);
            table.add("instance_transform","INSTANCE","FLOAT4X4",instances.transforms.len(), |range| json!(instances.transforms[range]
                .iter().map(|m| m.to_cols_array_2d()).collect::<Vec<_>>()));
            for attr in &instances.attrs {
                if attr.name != ".viewer" || domain != 5 || field.is_none() { table.data(&attr.name,"INSTANCE",&attr.data); }
            }
            if domain == 5 && let Some(field) = field {
                if table.range("INSTANCE",".viewer",instances.transforms.len()).is_empty() {
                    table.add(".viewer","INSTANCE",field_type(field),instances.transforms.len(), |_| json!([]));
                } else {
                    let proxy = simzone_realize::instance_proxy(instances);
                    viewer_field(&mut table,&proxy,Domain::Point,field,remaining)?;
                }
            }
            result["instances"] = table.finish();
        }
        if let Some(layers) = &geo.layers {
            let mut table = Table::new(page,"grease_pencil",select);
            table.length("LAYER",layers.rows.len());
            table.add("name","LAYER","STRING",layers.rows.len(), |range| json!(layers.rows[range].iter().map(|layer| &layer.name).collect::<Vec<_>>()));
            table.add("opacity","LAYER","FLOAT",layers.rows.len(), |range| json!(layers.rows[range].iter().map(|layer| layer.opacity).collect::<Vec<_>>()));
            for attr in &layers.attrs {
                if attr.name != ".viewer" || domain != 6 || field.is_none() { table.data(&attr.name,"LAYER",&attr.data); }
            }
            if domain == 6 && let Some(field) = field {
                if table.range("LAYER",".viewer",layers.rows.len()).is_empty() {
                    table.add(".viewer","LAYER",field_type(field),layers.rows.len(), |_| json!([]));
                } else {
                    viewer_field(&mut table,&layers.proxy(),Domain::Point,field,remaining)?;
                }
            }
            result["grease_pencil"] = table.finish();
        }
        if let Some(volume) = &geo.volume && let Ok(names) = volume.grid_names() {
            let mut table = Table::new(page,"volume",select);
            table.length("GRID",names.len());
            table.add("name","GRID","STRING",names.len(), |range| json!(names[range]));
            result["volume"] = table.finish();
        }
    }
    Ok(result)
}

pub struct GeometryComponents {
    pub layout: Json,
    pub instances: Option<InstanceColumns>,
}

pub struct InstanceColumns {
    pub handles: Vec<i32>,
    pub transforms: Vec<glam::Mat4>,
}

/// The geometry metadata and columns. Instance transforms stay in their native
/// representation: asking for the length must not serialize all their rows.
pub(in crate::blend_bridge) fn component_set(mut root: Geo) -> Result<GeometryComponents> {
    use ba_blend::mesh::{ATTR_FLOAT4, ATTR_INT8, ATTR_INT16_2D, ATTR_INT32_2D, ATTR_QUATERNION};
    fn column(name: &str, domain: &str, ty: &str, data: Json) -> Json {
        json!({"name": name, "domain": domain, "data_type": ty, "data": data})
    }
    fn data_column(name: &str, domain: &str, data: &Data) -> Json {
        let (ty, data) = match data {
            Data::Bool(v) => ("BOOLEAN", json!(v)),
            Data::Int(v) => ("INT", json!(v)),
            Data::Float(v) => ("FLOAT", json!(v)),
            Data::Vector(v) => ("FLOAT_VECTOR", json!(v)),
            Data::Matrix(v) => ("FLOAT4X4",
                json!(v.iter().map(|m| m.transpose().to_cols_array_2d()).collect::<Vec<_>>())),
        };
        column(name, domain, ty, data)
    }
    fn attributes(geo: &Geo, attrs: &[super::super::mesh_nodes::Attr], domain: impl Fn(Domain) -> &'static str,
        out: &mut Vec<Json>)
    {
        for attr in attrs {
            let at = domain(attr.domain);
            if attr.name == "position" {
                continue;
            }
            if let Some(name) = attr.name.strip_prefix(".ba_col_rgb.") && let Data::Vector(rgb) = &attr.data {
                let alpha = attrs.iter().find(|a| a.name.strip_prefix(".ba_col_a.") == Some(name));
                let alpha = alpha.and_then(|a| match &a.data { Data::Float(v) => Some(v), _ => None });
                let data: Vec<[f32; 4]> = rgb.iter().enumerate()
                    .map(|(i, &[r, g, b])| [r, g, b, alpha.and_then(|a| a.get(i).copied()).unwrap_or(1.0)]).collect();
                out.push(column(name, at, "FLOAT_COLOR", json!(data)));
            } else if let Some(name) = attr.name.strip_prefix(".ba_f2.").or_else(|| attr.name.strip_prefix(".ba_uv."))
                && let Data::Vector(v) = &attr.data
            {
                out.push(column(name, at, "FLOAT2", json!(v.iter().map(|v| [v[0], v[1]]).collect::<Vec<_>>())));
            } else if let Some((name, rest)) = attr.name.strip_prefix(super::super::mesh_nodes::HIDDEN_LAYER)
                .and_then(|n| n.split_once('\u{1}'))
            {
                let Some((data_type, "0")) = rest.split_once('.') else { continue };
                let part = |k: usize| {
                    let hidden = super::super::mesh_nodes::hidden_name(name, data_type.parse().unwrap_or(-1), k);
                    attrs.iter().find(|a| a.name == hidden)
                };
                match data_type.parse::<i16>() {
                    Ok(layer @ (ATTR_FLOAT4 | ATTR_QUATERNION)) => {
                        let parts: Vec<&Vec<f32>> = (0..4).filter_map(|k| match &part(k)?.data {
                            Data::Float(v) => Some(v), _ => None,
                        }).collect();
                        if let [w, x, y, z] = parts[..] {
                            let data: Vec<[f32; 4]> = (0..w.len()).map(|i| [w[i], x[i], y[i], z[i]]).collect();
                            let ty = if layer == ATTR_QUATERNION { "QUATERNION" } else { "FLOAT4" };
                            out.push(column(name, at, ty, json!(data)));
                        }
                    }
                    Ok(ATTR_INT8) => if let Data::Int(v) = &attr.data {
                        out.push(column(name, at, "INT8", json!(v)));
                    },
                    Ok(layer @ (ATTR_INT16_2D | ATTR_INT32_2D)) => {
                        if let (Data::Int(x), Some(Data::Int(y))) = (&attr.data, part(1).map(|a| &a.data)) {
                            let data: Vec<[i32; 2]> = x.iter().zip(y).map(|(&x, &y)| [x, y]).collect();
                            let ty = if layer == ATTR_INT16_2D { "INT16_2D" } else { "INT32_2D" };
                            out.push(column(name, at, ty, json!(data)));
                        }
                    }
                    _ => (),
                }
            } else if !attr.name.starts_with('.') && !attrs.iter().any(|typed| {
                typed.name.strip_prefix(".ba_f2.")
                    .or_else(|| typed.name.strip_prefix(".ba_uv."))
                    .or_else(|| typed.name.strip_prefix(".ba_col_rgb.")) == Some(attr.name.as_str())
            }) {
                out.push(data_column(&attr.name, at, &attr.data));
            }
        }
        let _ = geo;
    }
    let mut result = json!({"curves": null, "pointcloud": null, "instances": null, "volume": null});
    let mut columns = None;
    let components = std::mem::take(&mut root.components);
    for mut geo in std::iter::once(root).chain(components.into_iter().map(Rc::unwrap_or_clone)) {
        if let Some(curves) = &geo.curves {
            if geo.positions.is_empty() {
                continue;
            }
            let mut out = vec![column("position", "POINT", "FLOAT_VECTOR", json!(geo.positions))];
            attributes(&geo, &geo.attrs, |d| if d == Domain::Face { "CURVE" } else { "POINT" }, &mut out);
            if curves.cyclic.iter().any(|&v| v) && geo.attr("cyclic").is_none() {
                out.push(column("cyclic", "CURVE", "BOOLEAN", json!(curves.cyclic)));
            }
            if geo.attr("curve_type").is_none() {
                out.push(column("curve_type", "CURVE", "INT8", json!(vec![1; curves.ends.len()])));
            }
            result["curves"] = json!({"attributes": out});
        } else if geo.cloud && !geo.positions.is_empty() {
            let mut out = vec![column("position", "POINT", "FLOAT_VECTOR", json!(geo.positions))];
            attributes(&geo, &geo.attrs, |_| "POINT", &mut out);
            let kind = if geo.gaussian { "GAUSSIAN_SPLAT" } else { "POINTS" };
            result["pointcloud"] = json!({"type": kind, "attributes": out});
        }
        if let Some(instances) = geo.instances.take()
            && !instances.handles.is_empty()
        {
            let mut out = vec![
                column("position", "POINT", "FLOAT_VECTOR", Json::Null),
                column(".reference_index", "POINT", "INT", Json::Null),
                column("instance_transform", "POINT", "FLOAT4X4", Json::Null),
            ];
            attributes(&geo, &instances.attrs, |_| "POINT", &mut out);
            result["instances"] = json!({"attributes": out, "references": instances.references.len()});
            columns = Some(InstanceColumns { handles: instances.handles, transforms: instances.transforms });
        }
        if let Some(volume) = &geo.volume {
            result["volume"] = json!(volume.grid_info()?);
        }
    }
    Ok(GeometryComponents { layout: result, instances: columns })
}

fn editor_components(geo: &Geo, page: &Page, out: &mut Vec<Json>) {
    let slice = |len: usize| {
        let start = page.start.min(len);
        start..page.end.unwrap_or(len).min(len).min(start.saturating_add(4096)).max(start)
    };
    let kind = if geo.layers.is_some() { "GREASE_PENCIL" } else if geo.volume.is_some() { "VOLUME" }
        else if geo.curves.is_some() { "CURVE" } else if geo.cloud { "POINT_CLOUD" } else { "MESH" };
    if super::simzone_components::has_component(geo) {
        out.push(json!({"type":kind, "point_count":geo.positions.len(),"edge_count":geo.edges.len(),
            "corner_count":geo.corner_verts.len(),"face_count":geo.face_count(),
            "curve_count":geo.curves.as_ref().map_or(0, |curve| curve.ends.len()),
            "positions":&geo.positions[slice(geo.positions.len())], "edges":&geo.edges[slice(geo.edges.len())],
            "corner_vertices":&geo.corner_verts[slice(geo.corner_verts.len())]}));
    }
    if let Some(instances) = &geo.instances {
        out.push(json!({"type":"INSTANCES", "instance_count":instances.handles.len(),
            "transforms":instances.transforms[slice(instances.transforms.len())].iter().map(|m| m.to_cols_array()).collect::<Vec<_>>()}));
    }
    for child in &geo.components { editor_components(child,page,out); }
}

fn editor_json(capture: &Capture, page: &Page, remaining: &mut usize) -> Result<Json> {
    let mut items = Vec::with_capacity(capture.items.len());
    let mut geometry = None;
    for item in &capture.items {
        let data = match &item.value {
            Value::Geo(geo) => {
                geometry = geo.as_deref();
                let mut components = Vec::new();
                if let Some(geo) = geometry { editor_components(geo,page,&mut components); }
                json!({"components":components})
            }
            Value::Field(field) => if let Some(geo) = geometry {
                let component = if geo.curves.is_some() { "curves" } else { "mesh" };
                let domain = match capture.domain {
                    0 => Domain::Point, 1 => Domain::Edge, 2 | 4 => Domain::Face, 3 => Domain::Corner,
                    _ => attr_domain(geo,&item.value),
                };
                let mut select = Select::All;
                let mut table = Table::new(page,component,&mut select);
                viewer_field(&mut table,geo,domain,&item.value,remaining)?;
                let domain = domain_name(domain,component);
                let values = table.columns.pop().and_then(|mut column| column.as_object_mut()?.remove("data"));
                json!({"domain":domain,"values":values})
            } else {
                match &**field {
                    Field::Const(super::Scalar::Bool(x)) => json!(x),
                    Field::Const(super::Scalar::Int(x)) => json!(x),
                    Field::Const(super::Scalar::Float(x)) => json!(x),
                    Field::Const(super::Scalar::Vector(x)) => json!(x),
                    _ => json!({"domain":null,"values":null}),
                }
            },
            Value::Text(value) => json!(value),
            Value::Color(value) => json!(value),
            Value::Rotation(value) => json!(value.to_array()),
            Value::Matrix(value) => json!(value.to_cols_array()),
            Value::Object(_) | Value::Collection(_) | Value::Material(_) | Value::Image(_) | Value::Font(_) | Value::Sound(_) => json!(item.id_name),
            Value::Bundle(_) | Value::List(..) | Value::Closure(_) => value_table(&item.value,0,page)?,
            Value::Grid(Some(grid)) => json!({"length": grid.len()}),
            Value::TypedGrid(grid) => json!({"length": grid.topology.active.len()}),
            Value::Grid(None) => Json::Null,
        };
        items.push(json!({"identifier":item.identifier,"name":item.name,"type":item.socket_type,"data":data}));
    }
    Ok(json!({"start":page.start,"items":items}))
}

fn field_type(field: &Value) -> &'static str {
    use super::mesh_nodes::Kind;
    match field {
        Value::Field(field) if matches!(&**field, Field::Color(..)) => "FLOAT_COLOR",
        Value::Field(field) => match field.kind() { Kind::Bool => "BOOLEAN", Kind::Int => "INT", Kind::Float => "FLOAT", Kind::Vector => "FLOAT_VECTOR", Kind::Matrix => "FLOAT4X4" },
        Value::Color(_) => "FLOAT_COLOR", Value::Rotation(_) => "QUATERNION", Value::Matrix(_) => "FLOAT4X4",
        _ => "",
    }
}

pub(in crate::blend_bridge::eval) fn evaluate(file: &Blend<'_>, request: &Request, input: Input<'_>, remaining: &mut usize, context: &NodesContext<'_>) -> Result<Capture> {
    let group = modifier_group(file, request.modifier).context("Viewer modifier has no node group")?;
    let input = geometry_input(file,input,request.owner)?;
    let inputs = file.get(request.modifier).and_then(ModifierInputs::read);
    super::simzone::evaluate_viewer(file,group,input,remaining,context,request.owner,inputs,request.modifier,&request.path)
}

fn single(value: &Value) -> Json {
    use super::Scalar;
    match value {
        Value::Field(field) => match &**field {
            Field::Const(Scalar::Bool(v)) => json!(v),
            Field::Const(Scalar::Int(v)) => json!(v),
            Field::Const(Scalar::Float(v)) => json!(v),
            Field::Const(Scalar::Vector(v)) => json!(v),
            _ => Json::Null,
        },
        Value::Text(v) => json!(v),
        Value::Color(v) => json!(v),
        Value::Matrix(v) => json!(v.to_cols_array_2d()),
        Value::Rotation(v) => json!(v.to_array()),
        Value::Object(v) | Value::Collection(v) | Value::Material(v) | Value::Image(v) | Value::Font(v) | Value::Sound(v) => json!(v),
        Value::Geo(Some(v)) => json!({"points":v.positions.len(),"edges":v.edges.len(),"faces":v.face_count()}),
        Value::List(v,_) => json!({"length":v.len()}),
        Value::Bundle(v) => json!({"length":v.len()}),
        _ => Json::Null,
    }
}

fn type_label(id: &str) -> &str {
    match id {
        "NodeSocketBool" => "Boolean",
        "NodeSocketColor" => "Color",
        "NodeSocketInt" => "Integer",
        "NodeSocketMatrix" => "Matrix",
        "NodeSocketRotation" => "Rotation",
        _ => id.strip_prefix("NodeSocket").unwrap_or(id),
    }
}

fn value_table(value: &Value, closure_side: i8, page: &Page) -> Result<Json> {
    let mut select = Select::All;
    let mut table = Table::new(page,"value",&mut select);
    match value {
        Value::Closure(Some(closure)) => {
            let (inputs,outputs) = closure.signature();
            let mut rows = Vec::new();
            for (side,name,sockets) in [(1,"Input",inputs),(2,"Output",outputs)] {
                if closure_side == 0 || closure_side == side {
                    rows.extend(sockets.iter().filter(|s| s.idname != "NodeSocketVirtual" && s.flag & super::SOCK_UNAVAIL == 0)
                        .map(|s| (name,s.name.as_str(),type_label(&s.idname))));
                }
            }
            table.length("SIGNATURE",rows.len());
            if closure_side == 0 {
                table.add("Interface","SIGNATURE","STRING",rows.len(),|r| json!(rows[r].iter().map(|row| row.0).collect::<Vec<_>>()));
            }
            table.add("Identifier","SIGNATURE","STRING",rows.len(),|r| json!(rows[r].iter().map(|row| row.1).collect::<Vec<_>>()));
            table.add("Type","SIGNATURE","STRING",rows.len(),|r| json!(rows[r].iter().map(|row| row.2).collect::<Vec<_>>()));
        }
        Value::List(values,_) => {
            table.length("LIST",values.len());
            if !values.is_empty() {
                table.add("Value","LIST","VALUE",values.len(),|r| Json::Array(values[r].iter().map(single).collect()));
            }
        }
        Value::Bundle(bundle) => {
            fn walk<'a>(prefix: &str, bundle: &'a super::simzone_values::Bundle, rows: &mut Vec<(String,&'a str,&'a Value)>) {
                for (key,ty,value) in bundle {
                    let path = if prefix.is_empty() { key.clone() } else { format!("{prefix}/{key}") };
                    if let Value::Bundle(bundle) = value {
                        rows.push((path.clone(),type_label(ty),value));
                        walk(&path,bundle,rows);
                    } else {
                        rows.push((path,type_label(ty),value));
                    }
                }
            }
            let mut rows = Vec::new();
            walk("",bundle,&mut rows);
            table.length("BUNDLE",rows.len());
            if !rows.is_empty() {
                table.add("Identifier","BUNDLE","STRING",rows.len(),|r| json!(rows[r].iter().map(|row| &row.0).collect::<Vec<_>>()));
                table.add("Type","BUNDLE","STRING",rows.len(),|r| json!(rows[r].iter().map(|row| row.1).collect::<Vec<_>>()));
                table.add("Value","BUNDLE","VALUE",rows.len(),|r| Json::Array(rows[r].iter().map(|row| single(row.2)).collect()));
            }
        }
        Value::Closure(None) => table.length("SIGNATURE",0),
        value => {
            table.length("VALUE",1);
            table.add("Value","VALUE","VALUE",1,|r| if r.is_empty() { json!([]) } else { json!([single(value)]) });
        }
    }
    Ok(table.finish())
}

fn socket_item_id(id: &str) -> Option<i64> {
    match id {
        "Geometry" => Some(0),
        "Value" => Some(1),
        _ => id.strip_prefix("Item_")?.parse().ok(),
    }
}

fn bundle_item(mut value: &Value, keys: &[String]) -> Result<Value> {
    for key in keys {
        ensure!(super::simzone_values::valid_bundle_key(key),"invalid Viewer bundle key");
        let Value::Bundle(bundle) = value else { anyhow::bail!("Viewer item '{key}' is not inside a bundle"); };
        value = &bundle.iter().find(|(name,_,_)| name == key)
            .with_context(|| format!("Viewer bundle item '{key}' is missing"))?.2;
    }
    Ok(value.clone())
}

fn scope(
    interp: &mut super::Interp<'_, '_>, root: &Rc<super::Frame>, path: &Path, advancing: bool,
) -> Result<Rc<super::Frame>> {
    let find = |frame: &super::Frame,id:i64,kind:&str| frame.tree.nodes.iter().position(|node|
        i64::from(node.identifier) == id && node.idname == kind);
    let mut frame = root.clone();
    let ordered = path.page.zones.iter().any(|step| step.first().and_then(Json::as_str) == Some("GROUP"));
    let mut groups = path.groups.iter();
    let last_simulation = advancing.then(|| path.page.zones.iter().rposition(|step| step.first().and_then(Json::as_str) == Some("SIMULATION"))).flatten();
    for (at,step) in path.page.zones.iter().enumerate() {
        let kind = step.first().and_then(Json::as_str).context("Viewer scope is missing a kind")?;
        let id = step.get(1).and_then(Json::as_i64).context("Viewer scope is missing a node")?;
        let node_type = match kind {
            "GROUP" => "GeometryNodeGroup",
            "REPEAT" => "GeometryNodeRepeatOutput",
            "FOREACH" => "GeometryNodeForeachGeometryElementOutput",
            "SIMULATION" => "GeometryNodeSimulationOutput",
            "CLOSURE" => "NodeEvaluateClosure",
            _ => anyhow::bail!("unknown Viewer scope '{kind}'"),
        };
        while !ordered && find(&frame,id,node_type).is_none() {
            let group = *groups.next().context("Viewer scope node is missing")?;
            let call = find(&frame,group,"GeometryNodeGroup").context("Viewer group call is missing")?;
            frame = interp.group_frame(&frame,call)?;
        }
        let index = find(&frame,id,node_type).context("Viewer scope node is missing")?;
        frame = match kind {
            "GROUP" => interp.group_frame(&frame,index)?,
            "REPEAT" => {
                let iteration = step.get(2).and_then(Json::as_i64).and_then(|i| i32::try_from(i).ok())
                    .context("invalid Viewer repeat iteration")?;
                interp.drive(|interp| interp.repeat_viewer_frame(&frame,index,iteration))?
            }
            "FOREACH" => {
                let iteration = step.get(2).and_then(Json::as_u64).and_then(|i| usize::try_from(i).ok())
                    .context("invalid Viewer foreach inspection index")?;
                interp.drive(|interp| interp.foreach_viewer_frame(&frame,index,iteration))?
            }
            "CLOSURE" => {
                let (body,output) = interp.drive(|interp| interp.closure_frame(&frame,index))?.context("Viewer closure is empty")?;
                ensure!(step.get(2).and_then(Json::as_i64) == Some(i64::from(body.tree.nodes[output].identifier)),
                    "Viewer closure definition no longer matches the evaluated closure");
                body
            }
            "SIMULATION" => {
                if interp.simulation.is_none() { return Err(super::simzone::NeedsState.into()); }
                if advancing && let Some(socket) = frame.tree.nodes[index].outputs.iter()
                    .find(|socket| socket.idname != "NodeSocketVirtual" && socket.flag & super::SOCK_UNAVAIL == 0)
                {
                    interp.drive(|interp| interp.output(&frame,index,socket.old))?;
                }
                frame
            }
            _ => unreachable!(),
        };
        if last_simulation == Some(at) { return Ok(frame); }
    }
    if !ordered {
        for &group in groups {
            let call = find(&frame,group,"GeometryNodeGroup").context("Viewer group call is missing")?;
            frame = interp.group_frame(&frame,call)?;
        }
    }
    Ok(frame)
}

/// Captures a Viewer relative to an already initialized group or zone body frame.
pub(super) fn capture_frame(interp: &mut super::Interp<'_, '_>, root: &Rc<super::Frame>, path: &Path, advancing: bool) -> Result<Option<Capture>> {
    let file = interp.file;
    let frame = scope(interp,root,path,advancing)?;
    if advancing && path.page.zones.iter().any(|step| step.first().and_then(Json::as_str) == Some("SIMULATION")) {
        return Ok(None);
    }
    let index = frame.tree.nodes.iter().position(|node| i64::from(node.identifier) == path.viewer)
        .context("Viewer node is missing")?;
    let node = &frame.tree.nodes[index];
    ensure!(node.idname == "GeometryNodeViewer", "Viewer path does not end at a Viewer node");
    ensure!(node.flag & super::NODE_MUTED == 0, "Viewer node is muted");
    let domain = file.get(frame.tree.old).and_then(|tree| tree.get(node.old))
        .and_then(|node| node.follow("storage")).map_or(-1, |storage| storage.int("domain"));
    let mut ports = node.inputs.iter().filter(|socket| socket.flag & super::SOCK_UNAVAIL == 0 && socket.idname != "NodeSocketVirtual");
    if path.editor {
        let items = ports.map(|socket| {
            let value = interp.drive(|interp| interp.input(&frame,index,socket))?;
            let id_name = match value {
                Value::Object(id) | Value::Collection(id) | Value::Material(id) | Value::Image(id) | Value::Font(id) | Value::Sound(id) =>
                    file.get(id).map(|id| id.id_name().to_owned()),
                _ => None,
            };
            Ok(EditorItem { identifier:socket.identifier.clone(),name:socket.name.clone(),socket_type:socket.idname.clone(),value,id_name })
        }).collect::<Result<_>>()?;
        return Ok(Some(Capture {geo:None,field:None,table:None,domain,items}));
    }
    let mut previous = None;
    let item = ports.find(|socket| {
        if path.item.map_or(is_geometry(socket), |id| socket_item_id(&socket.identifier) == Some(id)) { return true; }
        if is_geometry(socket) { previous = Some(*socket); }
        false
    }).context("Viewer item is missing")?;
    let value = interp.drive(|interp| interp.input(&frame,index,item))?;
    let value = bundle_item(&value,&path.page.bundle)?;
    let (value,side) = if path.page.geometry_is_bundle || !path.page.geometry_bundle.is_empty() {
        let Value::Geo(Some(geometry)) = value else { anyhow::bail!("Viewer item has no geometry bundle"); };
        (bundle_item(&Value::Bundle(geometry.bundle.0.clone()),&path.page.geometry_bundle)?,path.page.geometry_closure)
    } else { (value,path.page.closure) };
    ensure!((0..=2).contains(&side),"invalid Viewer closure interface");
    let (geo,field,table) = match &value {
        Value::Geo(geo) => {
            // Only the first field following a geometry item gets captured by the Viewer.
            let mut field = None;
            if is_geometry(item) {
                for socket in ports.take_while(|s| !is_geometry(s)).filter(|s| matches!(s.type_code,0|1|2|4|6|14|15|16)) {
                    let value = interp.drive(|interp| interp.input(&frame,index,socket))?;
                    if matches!(value,Value::Field(_) | Value::Color(_) | Value::Rotation(_) | Value::Matrix(_)) {
                        field = Some(value);
                        break;
                    }
                }
            }
            (geo.clone(),field,None)
        }
        Value::Field(field) if !matches!(&**field,Field::Const(_)) && let Some(previous) = previous => {
            let Value::Geo(geo) = interp.drive(|interp| interp.input(&frame,index,previous))? else {
                anyhow::bail!("preceding Viewer item is not geometry");
            };
            (geo,Some(value),None)
        }
        _ => (None,None,Some((value,side))),
    };
    Ok(Some(Capture { geo, field, table, domain, items: Vec::new() }))
}
