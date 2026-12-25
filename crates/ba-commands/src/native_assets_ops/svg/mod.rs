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
use ba_core::dom::{Handle, Kind, LegacyBezierPoint, LegacySplineGeometry, NativeEngine};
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
    fill: Option<String>,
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

fn style_prop(node: &parser::Node, key: &str) -> Option<String> {
    if let Some(style) = node.attr("style") {
        for decl in style.split(';') {
            if let Some((k, v)) = decl.split_once(':')
                && k.trim().eq_ignore_ascii_case(key)
            {
                return Some(v.trim().to_owned());
            }
        }
    }
    node.attr(key).map(|s| s.trim().to_owned())
}

fn bezier_spline(spline: geometry::Spline, xform: DMat3, scale: f64) -> ExtractedSpline {
    let to_bl = |pt: (f64, f64)| {
        let v = xform * glam::DVec3::new(pt.0, pt.1, 1.);
        [(v.x * scale) as f32, (-v.y * scale) as f32, 0.]
    };
    ExtractedSpline {
        cyclic: spline.closed,
        points: spline.points.into_iter().map(|p| {
            let co = (p.x, p.y);
            LegacyBezierPoint {
                coordinates: [p.handle_left.unwrap_or(co), co, p.handle_right.unwrap_or(co)].map(to_bl),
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

struct ExtractedCurve {
    name: String,
    fill: Option<String>,
    splines: Vec<ExtractedSpline>,
}

fn local_tag(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn walk_dom(
    dom: &parser::Dom,
    node_idx: usize,
    ctx: &Context,
    id_map: &HashMap<String, usize>,
    scale: f64,
    out: &mut Vec<ExtractedCurve>,
    depth: usize,
) -> Result<(), String> {
    if depth > 64 {
        return Ok(());
    }
    let node = &dom.nodes[node_idx];
    let tag = local_tag(&node.name);
    if matches!(tag, "defs" | "style" | "metadata" | "title" | "desc" | "clippath" | "mask") {
        return Ok(());
    }
    let mut next_ctx = ctx.clone();
    if let Some(tr) = node.attr("transform") {
        next_ctx.transform *= parse_transform(tr);
    }
    if let Some(fill) = style_prop(node, "fill") {
        next_ctx.fill = if fill.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(fill)
        };
    }
    let use_fill = next_ctx.fill.is_some();
    let base_name = node
        .attr("id")
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Curve_{}", out.len()));

    match tag {
        "svg" | "g" | "a" | "symbol" => {
            if tag == "svg" {
                if let Some(w) = node.attr("width").and_then(|s| util::parse_coord(s, ctx.width).ok())
                {
                    next_ctx.width = w;
                }
                if let Some(h) = node.attr("height").and_then(|s| util::parse_coord(s, ctx.height).ok())
                {
                    next_ctx.height = h;
                }
                if let Some(vb) = node.attr("viewbox") {
                    let nums = util::parse_array_of_floats(vb);
                    if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                        let sx = next_ctx.width / nums[2];
                        let sy = next_ctx.height / nums[3];
                        let vb_mat = DMat3::from_cols_array(&[
                            sx,
                            0.0,
                            0.0,
                            0.0,
                            sy,
                            0.0,
                            -nums[0] * sx,
                            -nums[1] * sy,
                            1.0,
                        ]);
                        next_ctx.transform *= vb_mat;
                    }
                }
            }
            for &child in &node.children {
                walk_dom(dom, child, &next_ctx, id_map, scale, out, depth + 1)?;
            }
        }
        "use" => {
            if let Some(href) = node.attr("href").or_else(|| node.attr("xlink:href"))
                && let Some(target_id) = href.strip_prefix('#')
                && let Some(&target_idx) = id_map.get(target_id)
            {
                let x = node
                    .attr("x")
                    .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                    .unwrap_or(0.0);
                let y = node
                    .attr("y")
                    .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                    .unwrap_or(0.0);
                let mut use_ctx = next_ctx.clone();
                use_ctx.transform *= DMat3::from_cols_array(&[1., 0., 0., 0., 1., 0., x, y, 1.]);
                walk_dom(dom, target_idx, &use_ctx, id_map, scale, out, depth + 1)?;
            }
        }
        "path" => {
            if let Some(d) = node.attr("d") {
                let mut splines = geometry::PathParser::new(d, use_fill)?.parse()?;
                for sp in &mut splines {
                    sp.fix_up_closing_handles();
                }
                let splines: Vec<_> = splines
                    .into_iter()
                    .filter(|sp| !sp.points.is_empty())
                    .map(|sp| bezier_spline(sp, next_ctx.transform, scale))
                    .collect();
                if !splines.is_empty() {
                    out.push(ExtractedCurve {
                        name: base_name,
                        fill: next_ctx.fill.clone(),
                        splines,
                    });
                }
            }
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
                let rx = node
                    .attr("rx")
                    .and_then(|s| util::parse_coord(s, next_ctx.width).ok())
                    .unwrap_or(0.0);
                let ry = node
                    .attr("ry")
                    .and_then(|s| util::parse_coord(s, next_ctx.height).ok())
                    .unwrap_or(rx);
                let (corners, rounded) = geometry::rect_corners(x, y, w, h, rx.min(w * 0.5), ry.min(h * 0.5));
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
                out.push(ExtractedCurve {
                    name: base_name,
                    fill: next_ctx.fill.clone(),
                    splines: vec![bezier_spline(spline, next_ctx.transform, scale)],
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
                out.push(ExtractedCurve {
                    name: base_name,
                    fill: next_ctx.fill.clone(),
                    splines: vec![bezier_spline(sp, next_ctx.transform, scale)],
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
            let spline = geometry::Spline { points: vec![vector_point(x1, y1), vector_point(x2, y2)], closed: false };
            out.push(ExtractedCurve {
                name: base_name,
                fill: None,
                splines: vec![bezier_spline(spline, next_ctx.transform, scale)],
            });
        }
        "polyline" | "polygon" => {
            if let Some(raw) = node.attr("points") {
                let coords = util::parse_array_of_floats(raw);
                let points: Vec<_> = coords.as_chunks::<2>().0.iter().map(|&[x, y]| vector_point(x, y)).collect();
                if points.len() >= 2 {
                    let spline = geometry::Spline { points, closed: tag == "polygon" || use_fill };
                    out.push(ExtractedCurve {
                        name: base_name,
                        fill: next_ctx.fill.clone(),
                        splines: vec![bezier_spline(spline, next_ctx.transform, scale)],
                    });
                }
            }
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
    let mut id_map = HashMap::new();
    for (idx, n) in dom.nodes.iter().enumerate() {
        if let Some(id) = n.attr("id") {
            id_map.insert(id.to_owned(), idx);
        }
    }
    let ctx = Context {
        transform: DMat3::IDENTITY,
        fill: Some("#000000".into()),
        width: 100.0,
        height: 100.0,
    };
    let mut extracted = Vec::new();
    walk_dom(&dom, dom.root, &ctx, &id_map, SVG_PX_TO_METERS, &mut extracted, 0).map_err(|e| {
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

            let mut mat_cache: HashMap<String, Handle> = HashMap::new();
            let mut created = Vec::new();
            for item in extracted {
                let cv = engine.legacy_curve_new(&item.name, "CURVE")?;
                if item.fill.is_some() {
                    engine.set_json(cv, "dimensions", json!("2D"))?;
                    engine.set_json(cv, "fill_mode", json!("BOTH"))?;
                } else {
                    engine.set_json(cv, "dimensions", json!("3D"))?;
                }
                for spline in item.splines {
                    engine.legacy_spline_append(cv, LegacySplineGeometry::Bezier {
                        points: &spline.points, cyclic: spline.cyclic,
                    }, false)?;
                }
                if let Some(fill_str) = &item.fill
                    && let Some((mat_key, (r, g, b))) = colors::parse_color(fill_str)
                {
                    let mat_h = match mat_cache.get(&mat_key) {
                        Some(&h) => h,
                        None => {
                            let mh = engine.create(Kind::Material, &format!("SVGMat_{mat_key}"))?;
                            let lin = [
                                util::srgb_to_linearrgb(r) as f32,
                                util::srgb_to_linearrgb(g) as f32,
                                util::srgb_to_linearrgb(b) as f32,
                                1.0,
                            ];
                            let _ = engine.set_json(mh, "diffuse_color", json!(lin));
                            if engine.enable_nodes(mh).is_ok()
                                && let Ok(Some(tree)) = engine.node_tree(mh)
                                && let Ok(nodes) = engine.nodes(tree)
                                && let Some(bsdf) = nodes.into_iter().find(|&n| {
                                    engine
                                        .value(n)
                                        .is_ok_and(|v| v.string("idname") == "ShaderNodeBsdfPrincipled")
                                })
                                && let Ok(sock) = engine.find_socket(bsdf, "Base Color")
                            {
                                let _ = engine.set_socket_color(sock, lin);
                            }
                            mat_cache.insert(mat_key, mh);
                            mh
                        }
                    };
                    let _ = engine.append_material(cv, mat_h);
                }
                let obj = engine.create_unlinked_object(&item.name, Some(cv))?;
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
    let raw = call
        .kwargs
        .get("filepath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::ValidationError,
                "Operator 'import_curve.svg' requires 'filepath'",
            )
        })?;
    let expanded = crate::expand_path(raw, &call.engine.file_path())?;
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let source = files.source(Path::new(&expanded))?;
    let bytes = files.read(&source)?;
    let text = std::str::from_utf8(&bytes).map_err(|e| {
        CommandError::new(
            ErrorCode::BlenderError,
            format!("Operator 'import_curve.svg': invalid UTF-8: {e}"),
        )
    })?;
    let col_name = source
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "SVG".into());
    let objects = import_svg_str(call.engine, text, &col_name)?;
    Ok(json!({
        "status": "FINISHED",
        "path": source.to_string_lossy(),
        "objects": objects,
    }))
}