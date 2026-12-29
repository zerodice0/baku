---
name: baku
description: Native agent-first 3D engine. Use `ba run` (Blood 0.0.23) for linked masters, multi-camera continuity, warm incremental workbench blocking, PBR/MatGraph, animation, GPU physics, Cycles rendering, baking, and `ba edit` for video, sheets, and audio.
---

# Baku

Author 3D scenes in Blood 0.0.23 with `use baku;` (Z-up, meters, XYZ Euler radians, scene-linear RGB via `baku.srgb`). `ba run` caches compiles, rolls back atomically on error, runs inline QA, and enables OIDN. For Blood syntax, run `blood guide` or load the `blood` skill.

## Core Workflows

1. **Warm Live-Session Loop:** Build or open once into `--session NAME`, iterate in place with tiny stdin edits via `ba run -` + `--preset workbench`, then save and render finals in Cycles.
2. **Reusable Linked Masters (`s.link_asset`):** Author shared assets once in `assets/<name>.blend`; link with `s.link_asset("assets/hero.blend", "Hero", true)?` for editable local overrides of the full hierarchy/collection; master edits propagate on reopen.
3. **One Continuous Scene per Beat (`s.shot`):** Keep connected cuts on one timeline and switch angles with `s.shot(baku.Shot { frame, name, camera })?` (dedicated camera per cut; `.glide()` for smooth motion).
4. **Built-in GPU Physics, `ba edit` & Farm:** `s.snow()` + `s.snow_look()`, `s.liquid(baku.Fluid { look: baku.liquid(.Water|.ArterialBlood|...), ... })` (`material: .None` for Beer-Lambert optics), `s.couple_snow_liquid(true)`, `o.hair`, `o.cloth`/`s.wardrobe`, `o.soft_body`, `ba edit` (`--project .`), and `ba farm` / `ba worker`.
5. **Cloud-Only In-DC Build & Bake (`--cloud-only`):** Uploads only the script, referenced inputs, and extensions to Pod 0, which compiles, solves physics, and shares the sealed `.blend` + `BASIM001` bake pod-to-pod inside the datacenter (returning only rendered frames, stdout, and CAS hashes; add `--pull-scene out.blend` to download the bake). Pass an ordered comma-separated preset fallback list (e.g. `--preset rtx5090,rtx4090,l40s`) or omit `--preset` to use the provider's default fallback order; chunk sizing is automatic. One-shot: `ba run scene.blood --provider studio --preset rtx5090,rtx4090,l40s --count 4 --cloud-only --frame_start 1 --frame_end 48 --out_dir frames`. Two-step warm session: `ba run scene.blood --session s01 --provider studio --preset rtx5090,rtx4090,l40s --cloud-only --keep-warm 10m`, edit via `ba run - --session s01 --provider studio --cloud-only`, then `ba --session s01 render.sequence --provider studio --count 4 --cloud-only --out_dir frames` (or `render.frame`).

## Quick Start (Warm Incremental Loop)

```sh
# 1. Build once (or open: ba --session s01 session.open --path shot.blend)
cat <<'EOF' > build.blood
use baku;
pub fn run(s: baku.Scene) needs { baku.Baku } fails { baku.BaError } {
    s.sky(0.08, 0.11, 0.16)?
    let hero = s.link_asset("assets/hero.blend", "Hero", true)?
    let _ = hero[0].key_loc(0u32, -1.0, 0.0, 0.5)?.key_loc(24u32, 1.4, 0.0, 0.5)?
    let _ = s.light(baku.area(140.0, 1.4).at(-1.6, -1.5, 2.4).look_at(0.0, 0.0, 0.5))?.hide_from_camera()?
    s.shot(baku.Shot { frame: 0u32, name: "Wide", camera: baku.camera(35.0).at(0.0, -5.0, 1.8).look_at(0.0, 0.0, 0.5) })?
    s.shot(baku.Shot { frame: 12u32, name: "Close", camera: baku.camera(75.0).at(1.2, -2.6, 1.0).look_at(0.2, 0.0, 0.5) })?
    s.lint()?
}
EOF
ba run build.blood --session s01 --preset workbench --render block.png

# 2. Iterate in place (< 0.5 s) — mutate only what changed on the open session
ba run - --session s01 --preset workbench --render check.png <<'EOF'
use baku;
pub fn run(s: baku.Scene) needs { baku.Baku } fails { baku.BaError } {
    let _ = s.object("Hero")?.at(0.2, 0.0, 0.5)?
    s.shot(baku.Shot { frame: 12u32, name: "Close", camera: baku.camera(65.0).at(1.0, -2.4, 1.1).look_at(0.2, 0.0, 0.5) })?
}
EOF

# 3. Save & render Cycles final once locked, then shut down
ba --session s01 session.save --path shot.blend
ba --session s01 render.frame --device GPU --samples 128 --path final.png
ba --session s01 session.shutdown
```

## Key Conventions & Discovery

- **4-step loop:** Build/edit in Blood -> render fast preview or `--views` contact sheet -> inspect image + `qa` -> refine in-place on `--session NAME`.
- **Multi-file modules:** Pass `ba run shot/main.blood` or `ba run ./shot/`; sibling `.blood` modules are compiled and cache-hashed automatically (no wrapper build scripts).
- **Typed CLI args (zero recompile):** Pass `-- beat=2 spp=96 out=b2`, `-- --beat 2`, or `--arg k=v`. Read with `baku.arg`, `arg_str`, `arg_u32`, `arg_i32`, `arg_f32`, `arg_bool`.
- **Chaining & return type:** Builders return handles; bind unused results with `let _ = ...` and end `run` with `s.lint()?`.
- **Warm live edits:** Pass `--session NAME` to keep the scene and Cycles worker warm; update objects/materials/lights/cameras in place without rebuilding unrelated parts.
- **Sim memory & caching:** Pass a `cache_dir` on multi-frame snow/coupled shots to stream compact `BSNOW002` (deduped + zstd) and `BFLUID01` frames to disk with flat RAM (`BAKU_SIM_RAM_BUDGET_MB`, default 512 MiB). Without `cache_dir`, zero bytes are written to disk and RAM stays bounded.
- **Video, sheets & audio — use `ba edit` only:** Assemble PNG/EXR sequences to MP4 (`conform`/`build`), compose labeled contact sheets (`sheet`), mix stems with ducking (`stem set`/`remove`), master loudness (`master --lufs -16 --true-peak -1.5`), and inspect/verify (`inspect --audio/--mix/--meter`, `verify --stems`). Never call external video/audio CLI tools.
- **Real 3D contact sheets:** Render asset/shot sheets directly in Baku (`--views`, `render.contact_sheet`, `s.beats`, `ba edit sheet`); use `--rulers` for orthographic meter scales.
- **Bounces, clamps & noise:** `s.render_settings(baku.RenderSettings { max_bounces: 64, glossy_bounces: 48 })?` changes the scene, so `ba run --render`, `render.frame`, `render.sequence`, and exports use it and Baku saves it. `Film.settings` takes the same struct for one render. What you leave out stays as it is. Light, dense hair needs many `glossy_bounces`.
- **Clean camera lights & color:** Call `.hide_from_camera()` on area/rim lights that cross the frame; check `s.lint()` and `qa` after edits. `s.color_config` accepts `curves: .Some(baku.CurveMapping { tone: "FILMLIKE", combined: [...] })`.
- **SDK & discovery:** Read `references/*.md` and `bindings/blood/*.blood` for signatures such as `s.sphere(name, r, n)` and `s.render_exr(film, frame, baku.ExrOptions { denoise: true }, "out.exr")?`. Use `ba guide`, `ba guide <section>`, `ba guide <ext-id> [topic]`, `ba commands`, `ba search <q>`, and `ba describe <cmd> [--full]`.

## Capabilities

| Area | Commands / Guide |
| --- | --- |
| Scripting | `ba run <file.blood\|dir/> [-- k=v]`, `ba program.run` (`ba guide run`) |
| Video & audio | `ba edit conform \| build \| sheet \| stem set \| master \| overlay set \| take pick \| inspect \| verify \| export` (`ba guide edit`) |
| Textures & bake | `ba texture`, `ba bake`, `ba bake.maps`, `ba bake.snow`, `ba bake.physics` (`ba guide bake`) |
| Physics (GPU) | `s.snow`, `s.blood_jet`/`s.liquid`/`s.vdb_smoke`, `s.couple_snow_liquid`, `s.wardrobe`, `ba fluid`, `ba cloth`, `ba rigid`, `ba softbody` (`ba guide snow`, `fluid`) |
| Shaders & rig | `s.graph(...)` (`ba guide shaders`), armature/pose/IK (`ba guide rig`) |
| Assets | `--in file.{blend,glb,gltf}`, `ba asset.import`, `ba asset.export`, `ba export.glb` (`ba guide assets`) |
| Farm & jobs | `ba farm`, `ba worker`, `ba status`, `ba job.wait` |
| QA & diff | `ba lint`, `ba image stats\|diff`, `ba spatial.clearance\|section`, `ba camera.fit`, `ba snapshot.save\|restore` (`ba guide qa`) |
| MCP | `ba mcp [--session NAME] [--edit DIR]` |

## Blood and JavaScript in Baku

Blood 0.0.20 programs define `pub fn run(s: baku.Scene)` and run in the daemon with
`ba run edit.blood`, `ba program.run --path edit.blood`, or the MCP `program_run` tool.
JavaScript remains available via `ba script`, `script.run` (MCP `script_run`), and
`ba run edit.js`; use the `bpy` API or `ba.shape` as appropriate. To switch languages
on one warm scene, keep the same `--session NAME` and pass `--daemon` for JavaScript
edits. See `ba guide js` for JavaScript and `ba macro` for batch replay.
