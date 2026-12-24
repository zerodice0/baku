//! Native session operations for `ba-cli` / `ba-mcp` `ba_call` so QA, inspection,
//! snapshots, contact sheets, asset import, and GPU physics run directly on the
//! `ba-core` native session directory without promoting to `ba-daemon`.
use super::{script, warm, write_atomic};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn confine_write_path(root: &Path, target: &Path) -> Result<PathBuf> {
    let base = fs::canonicalize(root)
        .with_context(|| format!("invalid root '{}'", root.display()))?;
    let cand = if target.is_absolute() { target.to_path_buf() } else { base.join(target) };
    let parent = cand.parent().context("output path missing parent directory")?;
    let canon_parent = fs::canonicalize(parent)
        .with_context(|| format!("output parent directory missing for '{}'", target.display()))?;
    ensure!(canon_parent.starts_with(&base), "output path '{}' escapes root '{}'", target.display(), base.display());
    let file_name = cand.file_name().context("output path missing filename")?;
    let resolved = canon_parent.join(file_name);
    match fs::symlink_metadata(&resolved) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(resolved),
        Err(e) => Err(e.into()),
        Ok(_) => {
            let canon = fs::canonicalize(&resolved)
                .with_context(|| format!("cannot resolve output path '{}'", target.display()))?;
            ensure!(canon.starts_with(&base), "output symlink '{}' escapes root '{}'", target.display(), base.display());
            Ok(canon)
        }
    }
}

fn cwd_root(p: &Value) -> Result<PathBuf> {
    if let Some(r) = p.get("root").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        Ok(PathBuf::from(r))
    } else {
        Ok(std::env::current_dir()?)
    }
}

pub(super) fn eval_js(dir: &Path, code: &str, params: Value, root: Option<&Path>) -> Result<Value> {
    let mut req = json!({ "code": code, "params": params });
    if let Some(r) = root {
        req["root"] = json!(r);
    }
    let mut out = script::run(dir, &req)?;
    Ok(out["result"].take())
}

fn copy_head(from: &Path, to: &Path) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(to.parent().context("missing session directory")?)?;
    std::io::copy(&mut fs::File::open(from)?, &mut tmp)?;
    tmp.as_file().sync_all()?;
    tmp.persist(to)?;
    Ok(())
}

fn validate_snap_name(name: &str) -> Result<&str> {
    let n = name.trim();
    ensure!(
        !n.is_empty()
            && n.len() <= 64
            && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')),
        "error[BA201]: snapshot name must be 1..64 ASCII letters, digits, '_' or '-'"
    );
    Ok(n)
}

const SCENE_SUMMARY: &str = r#"
const parts = {};
for (const p of ba.shape.doc.list()) {
    parts[p.name] = {
        mat: p.mat ?? null,
        visible: p.visible !== false,
        bbox: p.bbox ?? null,
    };
}
return { parts, info: ba.shape.doc.info() };
"#;

fn summarize(staged: &mut ba_native_script::Staged) -> Result<Value> {
    let mut reply = staged.run("script.run", &json!({"code":SCENE_SUMMARY}))?;
    let mut summary = reply["result"].take();
    if let Some(parts) = summary["parts"].as_object_mut() {
        for (name, vertices, triangles) in staged.mesh_counts() {
            if let Some(part) = parts.get_mut(name) {
                part["vertices"] = json!(vertices);
                part["triangles"] = json!(triangles);
            }
        }
    }
    Ok(summary)
}

/// Whether two summaries of one part differ. Baku 0.7.5 and older recorded
/// zero for every count, so a zero count is not compared.
fn part_changed(a: &Value, b: &Value) -> bool {
    ["mat", "visible", "bbox"].iter().any(|key| a[key] != b[key])
        || ["vertices", "triangles"].iter().any(|key| a[key] != b[key] && a[key] != 0 && b[key] != 0)
}

pub(super) fn dispatch(dir: &Path, cmd: &str, p: &Value) -> Result<Value> {
    let root = cwd_root(p)?;
    match cmd {
        "scene.overlaps" => super::spatial::overlaps(dir, p),
        "spatial.clearance" => super::spatial::clearance(dir, p),
        "spatial.lasso" => {
            let checkpoint = if p["scene"].as_str().is_none_or(|s| s.trim().is_empty())
                && dir.join("scene.bin").is_file()
            {
                Some(super::document::checkpoint(dir)?)
            } else {
                None
            };
            ba_core::lasso::run_standalone_lasso(p, checkpoint.as_deref())
                .map_err(|e| anyhow::anyhow!("{}", e.message))
        }
        "camera.fit" => {
            let target = p.get("target").or_else(|| p.get("objects")).cloned().unwrap_or_else(|| json!("all"));
            let opts = p.clone();
            eval_js(
                dir,
                r#"
                const { target, ...opts } = params;
                ba.shape.frame(target ?? "all", opts);
                return { ok: true, camera: ba.shape.doc.info().camera };
                "#,
                json!({ "target": target, "azimuth": opts["azimuth"], "elevation": opts["elevation"], "fill": opts["fill"], "fov": opts["fov"], "view": opts["view"], "dof": opts["dof"] }),
                None,
            )
        }
        "snapshot.save" => {
            let Some(raw_name) = p["name"].as_str() else {
                return Err(super::fallback("unnamed snapshot.save requires ba-daemon"));
            };
            let name = validate_snap_name(raw_name)?;
            let snap_dir = dir.join("snapshots");
            fs::create_dir_all(&snap_dir)?;
            let bin = dir.join("scene.bin");
            let snap_bin = snap_dir.join(format!("{name}.bin"));
            let copy_snapshot = || -> Result<()> {
                if bin.is_file() {
                    copy_head(&bin, &snap_bin)?;
                } else if snap_bin.try_exists()? {
                    fs::remove_file(&snap_bin)?;
                }
                Ok(())
            };
            let mut staged = match ba_native_script::open(dir) {
                Ok(staged) => staged,
                Err(err) => {
                    let _guard = ba_native_script::writer_lock(dir)?;
                    copy_snapshot()?;
                    if err.to_string().starts_with("snapshot session is read-only:") {
                        bail!("snapshot session is read-only: script.run requires reset or reopen");
                    }
                    return Err(err);
                }
            };
            copy_snapshot()?;
            let summary = summarize(&mut staged)?;
            write_atomic(&snap_dir.join(format!("{name}.json")), &serde_json::to_vec(&summary)?)?;
            Ok(json!({ "ok": true, "engine": "ba-core", "name": name, "parts": summary["parts"].as_object().map_or(0, Map::len) }))
        }
        "snapshot.list" => {
            let snap_dir = dir.join("snapshots");
            let mut names = Vec::new();
            if snap_dir.is_dir() {
                for e in fs::read_dir(&snap_dir)?.flatten() {
                    if let Some(stem) = e.path().file_stem().and_then(|s| s.to_str())
                        && e.path().extension().and_then(|s| s.to_str()) == Some("json")
                    {
                        names.push(stem.to_owned());
                    }
                }
            }
            names.sort();
            Ok(json!({ "ok": true, "snapshots": names }))
        }
        "snapshot.diff" => {
            let snap_dir = dir.join("snapshots");
            let from_name = p["from"].as_str().or_else(|| p["name"].as_str()).context("snapshot.diff requires 'name' or 'from'")?;
            let from_path = snap_dir.join(format!("{}.json", validate_snap_name(from_name)?));
            ensure!(from_path.is_file(), "error[BA202]: snapshot '{from_name}' not found");
            let from_val: Value = serde_json::from_slice(&fs::read(from_path)?)?;
            let to_val: Value = if let Some(to_name) = p["to"].as_str() {
                let tp = snap_dir.join(format!("{}.json", validate_snap_name(to_name)?));
                ensure!(tp.is_file(), "error[BA202]: snapshot '{to_name}' not found");
                serde_json::from_slice(&fs::read(tp)?)?
            } else {
                summarize(&mut ba_native_script::open(dir)?)?
            };
            let empty = Map::new();
            let a: BTreeMap<&String, &Value> = from_val["parts"].as_object().unwrap_or(&empty).iter().collect();
            let b: BTreeMap<&String, &Value> = to_val["parts"].as_object().unwrap_or(&empty).iter().collect();
            let mut added = Vec::new();
            let mut removed = Vec::new();
            let mut changed = Vec::new();
            let mut unchanged = 0usize;
            for (k, vb) in &b {
                match a.get(k) {
                    None => added.push((*k).clone()),
                    Some(va) if part_changed(va, vb) => changed.push((*k).clone()),
                    Some(_) => unchanged += 1,
                }
            }
            for k in a.keys() {
                if !b.contains_key(k) {
                    removed.push((*k).clone());
                }
            }
            let mut info_changed = Map::new();
            let ia = from_val["info"].as_object().unwrap_or(&empty);
            let ib = to_val["info"].as_object().unwrap_or(&empty);
            for (k, vb) in ib {
                if ia.get(k) != Some(vb) {
                    info_changed.insert(k.clone(), json!({ "from": ia.get(k).cloned().unwrap_or(Value::Null), "to": vb }));
                }
            }
            for (k, va) in ia {
                if !ib.contains_key(k) {
                    info_changed.insert(k.clone(), json!({ "from": va, "to": Value::Null }));
                }
            }
            Ok(json!({
                "ok": true,
                "from": from_name,
                "to": p["to"].as_str().unwrap_or("current"),
                "added": added,
                "removed": removed,
                "changed": changed,
                "info_changed": info_changed,
                "unchanged_count": unchanged,
            }))
        }
        "snapshot.restore" => {
            let name = validate_snap_name(p["name"].as_str().context("snapshot.restore requires 'name'")?)?;
            let snap_json = dir.join("snapshots").join(format!("{name}.json"));
            ensure!(snap_json.is_file(), "error[BA202]: snapshot '{name}' not found");
            let snap_bin = dir.join("snapshots").join(format!("{name}.bin"));
            let live_bin = dir.join("scene.bin");
            warm::stop(dir);
            let _guard = ba_native_script::writer_lock(dir)?;
            if snap_bin.is_file() {
                copy_head(&snap_bin, &live_bin)?;
            } else if live_bin.try_exists()? {
                fs::remove_file(&live_bin)?;
            }
            Ok(json!({ "ok": true, "engine": "ba-core", "restored": name }))
        }
        "render.contact_sheet" => {
            let out_path = PathBuf::from(
                p["path"].as_str().or_else(|| p["out"].as_str()).unwrap_or("contact_sheet.png"),
            );
            let resolved = confine_write_path(&root, &out_path)?;
            let tw = p["tile_width"].as_u64().or_else(|| p["width"].as_u64()).unwrap_or(400).clamp(1, u32::MAX as u64) as u32;
            let th = p["tile_height"].as_u64().or_else(|| p["height"].as_u64()).unwrap_or(tw as u64).clamp(1, u32::MAX as u64) as u32;
            let spp = p["samples"].as_u64().or_else(|| p["spp"].as_u64()).unwrap_or(12).clamp(1, u32::MAX as u64) as u32;
            let device = p["device"].as_str().unwrap_or("GPU");
            let denoise = p["denoise"].as_bool().unwrap_or(true);
            let mut info = if let Some(imgs) = p.get("images").and_then(Value::as_array) {
                let mut paths = Vec::with_capacity(imgs.len());
                for item in imgs {
                    if let Some(s) = item.as_str() {
                        paths.push(confine_write_path(&root, Path::new(s))?);
                    }
                }
                ensure!(!paths.is_empty(), "render.contact_sheet images array is empty");
                let cols = p["cols"].as_u64().unwrap_or_else(|| (paths.len() as f64).sqrt().ceil() as u64).clamp(1, paths.len() as u64) as usize;
                let (cw, ch) = crate::run_cmd::compose_sheet(&paths, cols, &resolved)?;
                json!({ "path": resolved, "width": cw, "height": ch, "tiles": paths.len() })
            } else if let Some(views_arr) = p.get("views").and_then(Value::as_array) {
                let mut scripts = Vec::with_capacity(views_arr.len());
                for v in views_arr {
                    let mut s = String::new();
                    if let Some(fr) = v["frame"].as_i64() {
                        s.push_str(&format!("ba.shape._evalFrame({fr});"));
                    }
                    if let (Some(loc), Some(tgt)) = (v["location"].as_array(), v["target"].as_array()) {
                        let lens = v["lens"].as_f64().unwrap_or(50.0);
                        s.push_str(&format!("ba.shape.camera({{at:{},look:{},lens:{lens}}});", json!(loc), json!(tgt)));
                    } else {
                        let az = v["azimuth"].as_f64().unwrap_or(32.0);
                        let el = v["elevation"].as_f64().unwrap_or(18.0);
                        s.push_str(&format!("ba.shape.frame('all',{{azimuth:{az},elevation:{el},fill:0.82}});"));
                    }
                    scripts.push(s);
                }
                let cols = p["cols"].as_u64().unwrap_or_else(|| (scripts.len() as f64).sqrt().ceil() as u64).clamp(1, scripts.len().max(1) as u64) as usize;
                crate::run_cmd::render_custom_sheet(dir, dir, &root, &scripts, None, cols, &resolved, (tw, th), spp, device, denoise)?
            } else if let Some(frames_arr) = p.get("frames").and_then(Value::as_array) {
                let scripts: Vec<String> = frames_arr.iter().filter_map(Value::as_i64).map(|f| format!("ba.shape._evalFrame({f});")).collect();
                let cols = p["cols"].as_u64().unwrap_or_else(|| (scripts.len() as f64).sqrt().ceil() as u64).clamp(1, scripts.len().max(1) as u64) as usize;
                crate::run_cmd::render_custom_sheet(dir, dir, &root, &scripts, None, cols, &resolved, (tw, th), spp, device, denoise)?
            } else {
                let preset = p["views"].as_str().or_else(|| p["preset"].as_str()).unwrap_or("four_angles");
                let preset = if matches!(preset, "four_angles" | "orbit" | "ortho3" | "4" | "8" | "3") { preset } else { "four_angles" };
                crate::run_cmd::render_contact_sheet(dir, dir, &root, preset, &resolved, (tw, th), spp, device, denoise)?
            };
            info["ok"] = json!(true);
            info["engine"] = json!("ba-core");
            info["preview"] = json!({ "path": resolved });
            Ok(info)
        }
        "asset.import" => {
            let path = p["path"].as_str().context("asset.import requires 'path'")?;
            // Resolve relative paths under root when provided
            let opts = p.clone();
            eval_js(dir, "return ba.shape.import(params.path, params.opts);", json!({ "path": path, "opts": opts }), Some(&root))
        }
        "cloth.presets" => eval_js(dir, "return ba.cloth.presets();", json!({}), None),
        "fluid.presets" => eval_js(dir, "return ba.fluid.presets();", json!({}), None),
        "cloth.solve" => eval_js(dir, "return ba.cloth.solve(params);", p.clone(), Some(&root)),
        "fluid.solve" => eval_js(dir, "return ba.fluid.solve(params);", p.clone(), Some(&root)),
        "rigid.solve" => eval_js(dir, "return ba.rigid.solve(params);", p.clone(), Some(&root)),
        other => bail!("error[BA404]: unsupported native op '{other}'"),
    }
}