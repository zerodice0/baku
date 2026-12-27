//! Native Blender 5.3 `import_curve.svg` over `NativeEngine`.
//!
//! Uses Blender's SVG geometry/path/color/unit rules (`colors.rs`, `geometry.rs`, `util.rs`)
//! and creates editable legacy Curve splines in a collection named after the SVG file.

#![allow(dead_code)]

mod colors;
mod geometry;
mod parser;
mod util;

#[cfg(feature = "script")]
use crate::handlers::assets::{Journal, SessionFiles};
#[cfg(feature = "script")]
use crate::native_assets_ops::files::FileHost;
#[cfg(feature = "script")]
use crate::native_script_ops::HostIoCall;
use ba_core::dom::{Kind, LegacyBezierPoint, LegacySplineGeometry, NativeEngine};
use ba_protocol::{CommandError, ErrorCode};
use glam::DMat3;
#[cfg(feature = "script")]
use serde_json::Value;
use serde_json::json;
use std::collections::HashMap;
#[cfg(feature = "script")]
use std::path::Path;

/// Scale factor Blender uses for SVG px -> metres (90 DPI / 1000 mm -> 1/90 in = 0.000282222... m;
/// stock `io_curve_svg` maps 1 SVG user unit (px at 90 DPI) to `1/90 * 0.0254` metres, then flips Y).
const SVG_PX_TO_METERS: f64 = 0.0254 / 90.0;

#[derive(Clone)]
struct Context {
    transform: DMat3,
    width: f64,
    height: f64,
}

fn parse_transform(attr: &str) -> DMat3 {
    let mut mat = DMat3::IDENTITY;
    let mut rest = attr.trim();
    while !rest.is_empty() {
        let Some(lp) = rest.find('(') else { break };
        let func = rest[..lp].trim().to_ascii_lowercase();
        let after = &rest[lp + 1..];
        let Some(rp) = after.find(')') else { break };
        let args = util::parse_array_of_floats(&after[..rp]);
        rest = after[rp + 1..].trim_start_matches([',', ' ', '\t', '\n', '\r']);
        let step = match func.as_str() {
            "matrix" if args.len() >= 6 => DMat3::from_cols_array(&[
                args[0], args[1], 0.0, args[2], args[3], 0.0, args[4], args[5], 1.0,
            ]),
            "translate" if !args.is_empty() => {
                let tx = args[0];
                let ty = args.get(1).copied().unwrap_or(0.0);
                DMat3::from_cols_array(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, tx, ty, 1.0])
            }
            "scale" if !args.is_empty() => {
                let sx = args[0];
                let sy = args.get(1).copied().unwrap_or(sx);
                DMat3::from_cols_array(&[sx, 0.0, 0.0, 0.0, sy, 0.0, 0.0, 0.0, 1.0])
            }
            "rotate" if !args.is_empty() => {
                let rad = args[0].to_radians();
                let (s, c) = rad.sin_cos();
                let rot = DMat3::from_cols_array(&[c, s, 0.0, -s, c, 0.0, 0.0, 0.0, 1.0]);
                if args.len() >= 3 {
                    let cx = args[1];
                    let cy = args[2];
                    let t1 = DMat3::from_cols_array(&[1., 0., 0., 0., 1., 0., cx, cy, 1.]);
                    let t2 = DMat3::from_cols_array(&[1., 0., 0., 0., 1., 0., -cx, -cy, 1.]);
                    t1 * rot * t2
                } else {
                    rot
                }
            }
            "skewx" if !args.is_empty() => {
                let t = args[0].to_radians().tan();
                DMat3::from_cols_array(&[1.0, 0.0, 0.0, t, 1.0, 0.0, 0.0, 0.0, 1.0])
            }
            "skewy" if !args.is_empty() => {
                let t = args[0].to_radians().tan();
                DMat3::from_cols_array(&[1.0, t, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0])
            }
            _ => DMat3::IDENTITY,
        };
        mat *= step;
    }
    mat
}

fn element_fill(node: &parser::Node) -> Option<&str> {
    if let Some(style) = node.attr("style").filter(|style| !style.is_empty()) {
        return Some(style.split(';').rev().find_map(|decl| {
            let (key, value) = decl.split_once(':')?;
            key.trim().eq_ignore_ascii_case("fill").then(|| value.trim())
        }).unwrap_or("#000"));
    }
    node.attr("fill").filter(|fill| !fill.is_empty())
}

#[derive(Clone, Copy, Default)]
struct Fill {
    enabled: bool,
    material: Option<usize>,
}

fn collect_styles(
    dom: &parser::Dom,
    node: usize,
    inherited: Option<Fill>,
    fills: &mut [Fill],
    palette: &mut Vec<[f64; 3]>,
    indices: &mut HashMap<String, Option<usize>>,
) {
    let element = &dom.nodes[node];
    let tag = local_tag(&element.name);
    let container = matches!(tag, "svg" | "g" | "defs" | "symbol");
    if !container && !matches!(tag, "path" | "rect" | "ellipse" | "circle" | "polygon" | "polyline") {
        return;
    }
    let value = element_fill(element).or(if inherited.is_some() { None } else { Some("#000") });
    let fill = if let Some(value) = value {
        if value.eq_ignore_ascii_case("none") {
            Fill::default()
        } else {
            // `SVGGetMaterial` shares a material between `#000` and `#000000`, but not with
            // a color name.
            let value = value.to_ascii_lowercase();
            let key = match value.strip_prefix('#') {
                Some(hex) if hex.len() == 3 => hex.chars().flat_map(|c| [c, c]).collect(),
                Some(hex) => hex.to_owned(),
                None => value.clone(),
            };
            let material = *indices.entry(key).or_insert_with(|| {
                let (_, (r, g, b)) = colors::parse_color(&value)?;
                let index = palette.len();
                palette.push([r, g, b]);
                Some(index)
            });
            Fill { enabled: true, material }
        }
    } else {
        inherited.unwrap_or_default()
    };
    fills[node] = fill;
    if container {
        for &child in &element.children {
            collect_styles(dom, child, Some(fill), fills, palette, indices);
        }
    }
}

// Blender's mathutils directional scale builds the matrix as I + (s - 1) aaᵀ
// in single precision, which matters for the tiny or negative SVG unit scale.
fn axis_scale(scale: f64) -> f64 {
    f64::from(1. + (scale as f32 - 1.))
}

fn bezier_spline(spline: geometry::Spline, xform: DMat3) -> ExtractedSpline {
    let to_bl = |pt: (f64, f64)| {
        let v = xform * glam::DVec3::new(pt.0, pt.1, 1.);
        [v.x as f32, v.y as f32, 0.]
    };
    let singleton = spline.points.len() == 1;
    ExtractedSpline {
        cyclic: spline.closed,
        points: spline.points.into_iter().map(|p| {
            let co = (p.x, p.y);
            let handle = |value: Option<_>| match value {
                Some(value) => to_bl(value),
                None if singleton => [0.; 3],
                None => to_bl(co),
            };
            LegacyBezierPoint {
                coordinates: [handle(p.handle_left), to_bl(co), handle(p.handle_right)],
                handle_types: [p.handle_left_type, p.handle_right_type].map(|kind| {
                    if kind == "VECTOR" { 2 } else { 0 }
                }),
                softbody_weight: 0.,
            }
        }).collect(),
    }
}

struct ExtractedSpline {
    cyclic: bool,
    points: Vec<LegacyBezierPoint>,
}

fn vector_point(x: f64, y: f64) -> geometry::SvgPoint {
    geometry::SvgPoint {
        x, y, handle_left: None, handle_right: None,
        handle_left_type: "VECTOR", handle_right_type: "VECTOR",
    }
}

struct ExtractedCurve<'a> {
    name: &'a str,
    fill: Fill,
    is_line: bool,
    splines: Vec<ExtractedSpline>,
}

fn local_tag(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

struct Walk<'a> {
    ids: HashMap<&'a str, usize>,
    classes: HashMap<&'a str, usize>,
    fills: &'a [Fill],
    scene_units: f64,
    remaining: usize,
    references: Vec<usize>,
    curves: Vec<ExtractedCurve<'a>>,
}

fn walk_dom<'a>(
    dom: &'a parser::Dom,
    node_idx: usize,
    ctx: &Context,
    walk: &mut Walk<'a>,
    depth: usize,
    instanced: bool,
) -> Result<(), String> {
    if depth > parser::MAX_DEPTH || walk.remaining == 0 {
        return Err("SVG instance expansion exceeds the document limit".into());
    }
    walk.remaining -= 1;
    let node = &dom.nodes[node_idx];
    let tag = local_tag(&node.name);
    if matches!(tag, "defs" | "style" | "metadata" | "title" | "desc" | "clippath" | "mask")
        || (tag == "symbol" && !instanced)
    {
        return Ok(());
    }
    let mut next_ctx = ctx.clone();
    if let Some(tr) = node.attr("transform") {
        next_ctx.transform *= parse_transform(tr);
    }
    let fill = walk.fills[node_idx];
    let use_fill = fill.enabled;
    let base_name = node
        .attr("id")
        .filter(|s| !s.is_empty())
        .unwrap_or("Curve");

    match tag {
        "svg" | "g" | "a" | "symbol" => {
            if matches!(tag, "svg" | "symbol") {
                let coord = |name, extent| {
                    node.attr(name).and_then(|s| util::parse_coord(s, extent).ok())
                };
                let w = coord("width", ctx.width).unwrap_or(ctx.width);
                let h = coord("height", ctx.height).unwrap_or(ctx.height);
                let mut x = coord("x", ctx.width).unwrap_or(0.);
                let mut y = coord("y", ctx.height).unwrap_or(0.);
                let (mut sx, mut sy) = if ctx.width != 0. && ctx.height != 0. {
                    (w / ctx.width, h / ctx.height)
                } else {
                    (1., 1.)
                };
                next_ctx.width = w;
                next_ctx.height = h;
                if let Some(vb) = node.attr("viewBox") {
                    let nums = util::parse_array_of_floats(vb);
                    if let &[vx, vy, vw, vh] = nums.as_slice() {
                        next_ctx.width = vw;
                        next_ctx.height = vh;
                        let (fit, tx, ty) = if vw != 0. && vh != 0. && w != 0. && h != 0. {
                            let fit = (w / vw).min(h / vh);
                            (fit, (w - vw * fit) / 2., (h - vh * fit) / 2.)
                        } else {
                            (1., 0., 0.)
                        };
                        let unit = node.attr("height").unwrap_or("").trim_end()
                            .trim_start_matches(|c: char| c.is_ascii_digit() || ".+-".contains(c))
                            .trim_start();
                        let physical = match (tag, unit) {
                            ("svg", "cm" | "mm" | "in" | "pt" | "pc") => {
                                util::units(unit).unwrap() / 90. * 1000. / 39.3701 / walk.scene_units
                            }
                            _ => 1.,
                        };
                        if vw != 0. && vh != 0. {
                            x += sx * (tx - vx);
                            y += sy * (ty - vy);
                        }
                        sx *= axis_scale(fit) * axis_scale(physical);
                        sy *= axis_scale(fit) * axis_scale(physical);
                        if tag == "svg" {
                            y -= sy * (vy + vh);
                        }
                    }
                }
                next_ctx.transform *= DMat3::from_cols_array(&[sx, 0., 0., 0., sy, 0., x, y, 1.]);
            }
            for &child in &node.children {
                walk_dom(dom, child, &next_ctx, walk, depth + 1, false)?;
            }
        }
        "use" => {
            if let Some(href) = node.attr("xlink:href")
                && let Some(&target_idx) = match href.strip_prefix('#') {
                    Some(id) => walk.ids.get(id),
                    None => walk.classes.get(href),
                }
                && !walk.references.contains(&target_idx)
            {
                let coord = |name, extent| {
                    node.attr(name).and_then(|s| util::parse_coord(s, extent).ok())
                };
                next_ctx.width = coord("width", next_ctx.width).unwrap_or(next_ctx.width);
                next_ctx.height = coord("height", next_ctx.height).unwrap_or(next_ctx.height);
                let x = coord("x", next_ctx.width).unwrap_or(0.);
                let y = coord("y", next_ctx.height).unwrap_or(0.);
                next_ctx.transform *= DMat3::from_cols_array(&[1., 0., 0., 0., 1., 0., x, y, 1.]);
                walk.references.push(target_idx);
                walk_dom(dom, target_idx, &next_ctx, walk, depth + 1, true)?;
                walk.references.pop();
            }
        }
        "path" => {
            // Blender creates one Curve per path, even if no command produces a spline.
            let mut splines = geometry::PathParser::new(node.attr("d").unwrap_or(""), use_fill)?.parse()?;
            for sp in &mut splines {
                sp.fix_up_closing_handles();
            }
            walk.curves.push(ExtractedCurve {
                name: base_name,
                fill,
                is_line: false,
                splines: splines
                    .into_iter()
                    .filter(|sp| !sp.points.is_empty())
                    .map(|sp| bezier_spline(sp, next_ctx.transform))
                    .collect(),
            });
        }
        "rect" => {
            let x = node
                .attr("x")
                .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                .unwrap_or(0.0);
            let y = node
                .attr("y")
                .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                .unwrap_or(0.0);
            let w = node
                .attr("width")
                .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                .unwrap_or(0.0);
            let h = node
                .attr("height")
                .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                .unwrap_or(0.0);
            if w > 0.0 && h > 0.0 {
                let rx = node.attr("rx").and_then(|s| util::parse_coord(s, x).ok());
                let ry = node.attr("ry").and_then(|s| util::parse_coord(s, y).ok());
                let (rx, ry) = match (rx, ry) {
                    (Some(rx), Some(ry)) => (rx.min(w * 0.5), ry.min(h * 0.5)),
                    (Some(r), None) | (None, Some(r)) => {
                        let r = r.min(w * 0.5).min(h * 0.5);
                        (r, r)
                    }
                    _ => (0., 0.),
                };
                let (corners, rounded) = geometry::rect_corners(x, y, w, h, rx, ry);
                let points = corners.into_iter().map(|(x, y, right)| {
                    let mut p = vector_point(x, y);
                    if let Some(handle) = right {
                        p.handle_right = Some(handle);
                        p.handle_right_type = "FREE";
                    } else if rounded {
                        p.handle_left = Some((x, y));
                        p.handle_left_type = "FREE";
                    }
                    p
                }).collect();
                let spline = geometry::Spline { points, closed: true };
                walk.curves.push(ExtractedCurve {
                    name: base_name,
                    fill,
                    is_line: false,
                    splines: vec![bezier_spline(spline, next_ctx.transform)],
                });
            }
        }
        "circle" | "ellipse" => {
            let cx = node
                .attr("cx")
                .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                .unwrap_or(0.0);
            let cy = node
                .attr("cy")
                .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                .unwrap_or(0.0);
            let (rx, ry) = if tag == "circle" {
                let r = node
                    .attr("r")
                    .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                    .unwrap_or(0.0);
                (r, r)
            } else {
                (
                    node.attr("rx")
                        .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                        .unwrap_or(0.0),
                    node.attr("ry")
                        .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                        .unwrap_or(0.0),
                )
            };
            if rx > 0.0 && ry > 0.0 {
                let quads = geometry::ellipse_points(cx, cy, rx, ry);
                let sp = geometry::Spline {
                    points: quads
                        .iter()
                        .map(|q| geometry::SvgPoint {
                            x: q[0].0,
                            y: q[0].1,
                            handle_left: Some(q[1]),
                            handle_right: Some(q[2]),
                            handle_left_type: "FREE",
                            handle_right_type: "FREE",
                        })
                        .collect(),
                    closed: true,
                };
                walk.curves.push(ExtractedCurve {
                    name: base_name,
                    fill,
                    is_line: false,
                    splines: vec![bezier_spline(sp, next_ctx.transform)],
                });
            }
        }
        "line" => {
            let x1 = node
                .attr("x1")
                .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                .unwrap_or(0.0);
            let y1 = node
                .attr("y1")
                .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                .unwrap_or(0.0);
            let x2 = node
                .attr("x2")
                .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                .unwrap_or(0.0);
            let y2 = node
                .attr("y2")
                .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                .unwrap_or(0.0);
            let spline = geometry::Spline { points: vec![vector_point(x1, y1), vector_point(x2, y2)], closed: true };
            walk.curves.push(ExtractedCurve {
                name: base_name,
                fill: Fill::default(),
                is_line: true,
                splines: vec![bezier_spline(spline, next_ctx.transform)],
            });
        }
        "polyline" | "polygon" => {
            let coords = util::parse_array_of_floats(node.attr("points").unwrap_or(""));
            let points: Vec<_> = coords.as_chunks::<2>().0.iter().map(|&[x, y]| vector_point(x, y)).collect();
            let closed = tag == "polygon";
            let splines = if points.is_empty() {
                Vec::new()
            } else {
                vec![bezier_spline(geometry::Spline { points, closed }, next_ctx.transform)]
            };
            walk.curves.push(ExtractedCurve {
                name: base_name,
                fill: if closed { fill } else { Fill::default() },
                is_line: false,
                splines,
            });
        }
        _ => {}
    }
    Ok(())
}

/// Import an SVG string into `engine`, creating a Collection named `collection_name` with
/// Blender Curve objects and fill materials. Returns created object names.
pub fn import_svg_str(
    engine: &mut NativeEngine,
    text: &str,
    collection_name: &str,
) -> Result<Vec<String>, CommandError> {
    let dom = parser::parse_document(text).map_err(|e| {
        CommandError::new(ErrorCode::BlenderError, format!("SVG import failed: {e}"))
    })?;
    import_document(engine, &dom, collection_name)
}

fn import_document(
    engine: &mut NativeEngine,
    dom: &parser::Dom,
    collection_name: &str,
) -> Result<Vec<String>, CommandError> {
    let mut ids = HashMap::new();
    let mut classes = HashMap::new();
    for (idx, n) in dom.nodes.iter().enumerate() {
        if let Some(id) = n.attr("id").filter(|id| !id.is_empty()) {
            ids.entry(id).or_insert(idx);
        }
        if let Some(class) = n.attr("class").filter(|class| !class.is_empty()) {
            classes.entry(class).or_insert(idx);
        }
    }
    let mut fills = vec![Fill::default(); dom.nodes.len()];
    let mut palette = Vec::new();
    collect_styles(dom, dom.root, None, &mut fills, &mut palette, &mut HashMap::new());
    let transform = DMat3::from_diagonal(glam::DVec3::new(
        axis_scale(SVG_PX_TO_METERS), axis_scale(-SVG_PX_TO_METERS), 1.,
    ));
    let ctx = Context { transform, width: 0., height: 0. };
    let scene_units = engine.active_scene().ok()
        .and_then(|scene| engine.get_json(scene, "unit_settings.scale_length").ok())
        .and_then(|value| value.as_f64()).unwrap_or(1.);
    let mut walk = Walk {
        ids, classes, fills: &fills, scene_units, remaining: dom.nodes.len() + 50_000,
        references: Vec::new(), curves: Vec::new(),
    };
    walk_dom(dom, dom.root, &ctx, &mut walk, 0, false).map_err(|e| {
        CommandError::new(ErrorCode::BlenderError, format!("SVG import failed: {e}"))
    })?;

    engine
        .transaction(|engine| {
            let scene = engine.active_scene()?;
            let master_col = engine
                .ptr(scene, "master_collection")?
                .ok_or_else(|| ba_core::dom::ShimError::missing("master_collection"))?;
            let svg_col = engine.create(Kind::Collection, collection_name)?;
            engine.link_child(master_col, svg_col)?;

            let manage_color = engine.scene_color_settings().display != "NONE";
            let mut materials = Vec::with_capacity(palette.len());
            for rgb in palette {
                let mat = engine.create(Kind::Material, "SVGMat")?;
                let [r, g, b] = rgb.map(|channel| {
                    let unit = channel / 255.;
                    if manage_color { util::srgb_to_linearrgb(unit) as f32 } else { unit as f32 }
                });
                engine.set_vec(mat, "diffuse_color", &[r, g, b, 1.])?;
                let tree = engine.ensure_node_tree(mat, "Shader Nodetree")?;
                for node in engine.nodes(tree)? {
                    engine.remove_node(tree, node)?;
                }
                let diffuse = engine.create_node(tree, "ShaderNodeBsdfDiffuse", "Diffuse BSDF")?;
                let output = engine.create_node_at(tree, "ShaderNodeOutputMaterial", "Material Output", [180., 0.])?;
                engine.populate_stock_node_sockets(tree, diffuse)?;
                engine.populate_stock_node_sockets(tree, output)?;
                let color = engine.find_socket(diffuse, "Color")?;
                engine.set_socket_color(color, [r, g, b, 0.])?;
                let bsdf = engine.find_socket(diffuse, "BSDF")?;
                let surface = engine.find_socket(output, "Surface")?;
                engine.create_link(tree, diffuse, bsdf, output, surface)?;
                materials.push(mat);
            }
            let mut created = Vec::with_capacity(walk.curves.len());
            for item in walk.curves {
                let cv = engine.legacy_curve_new(item.name, "CURVE")?;
                if item.fill.enabled || item.is_line {
                    engine.set_json(cv, "dimensions", json!("2D"))?;
                    engine.set_json(cv, "fill_mode", json!(if item.is_line { "NONE" } else { "BOTH" }))?;
                } else {
                    engine.set_json(cv, "dimensions", json!("3D"))?;
                }
                for spline in item.splines {
                    engine.legacy_spline_append(cv, LegacySplineGeometry::Bezier {
                        points: &spline.points, cyclic: spline.cyclic,
                    }, false)?;
                }
                if let Some(index) = item.fill.material {
                    engine.append_material(cv, materials[index])?;
                } else if item.fill.enabled {
                    engine.append_empty_material_slot(cv)?;
                }
                let obj = engine.create_unlinked_object(item.name, Some(cv))?;
                engine.link_object(svg_col, obj)?;
                created.push(engine.value(obj)?.id_name().to_owned());
            }
            Ok(created)
        })
        .map_err(|e| e.command_error())
}

/// Host I/O binding for `bpy.ops.import_curve.svg`.
#[cfg(feature = "script")]
pub fn import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let invalid = |message| CommandError::new(ErrorCode::ValidationError, message);
    let blend_path = call.engine.file_path();
    let inputs = if let Some(entries) = call.kwargs.get("files").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        let directory = call.kwargs.get("directory").and_then(Value::as_str).unwrap_or_default();
        let directory = crate::expand_path(directory, &blend_path)?;
        entries.iter().map(|entry| {
            let name = entry.get("name").and_then(Value::as_str)
                .filter(|name| !name.contains(['/', '\\', ':'])
                    && matches!(Path::new(name).components().next(), Some(std::path::Component::Normal(_))))
                .ok_or_else(|| invalid("Operator 'import_curve.svg' requires a filename in each files entry"))?;
            Ok(Path::new(&directory).join(name))
        }).collect::<Result<Vec<_>, CommandError>>()?
    } else {
        let raw = call.kwargs.get("filepath").and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("Operator 'import_curve.svg' requires 'filepath' or 'files'"))?;
        vec![crate::expand_path(raw, &blend_path)?.into()]
    };
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let mut imported = Vec::new();
    let mut objects = Vec::new();
    for path in inputs {
        let source = files.source(&path)?;
        let bytes = files.read(&source)?;
        // Blender reports malformed XML as a cancelled file, not a scene or I/O error.
        let Ok(text) = std::str::from_utf8(&bytes) else { continue };
        let Ok(dom) = parser::parse_document(text) else { continue };
        let col_name = source.file_name().map(|s| s.to_string_lossy()).unwrap_or("SVG".into());
        objects.extend(import_document(call.engine, &dom, &col_name)?);
        imported.push(source);
    }
    match imported.as_slice() {
        [] => Ok(json!({"status": "CANCELLED"})),
        [path] => Ok(json!({"status": "FINISHED", "path": path, "objects": objects})),
        _ => Ok(json!({"status": "FINISHED", "paths": imported, "objects": objects})),
    }
}