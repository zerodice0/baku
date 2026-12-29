---
name: baku
description: Native agent-first 3D engine. Use `ba run` (Blood 0.0.23) for linked masters, multi-camera continuity, warm incremental workbench blocking, PBR/MatGraph, animation, GPU physics, Cycles rendering, baking, and `ba edit` for video, sheets, and audio.
---

# Baku

Author 3D scenes in Blood 0.0.23 with `use baku;` (Z-up, meters, XYZ Euler radians, scene-linear RGB via `baku.srgb`). `ba run` caches compiles, rolls back atomically on error, runs inline QA, and enables OIDN. For Blood syntax, run `blood guide` or load the `blood` skill.

## Core Workflows

1. **Warm Live-Session Loop:** Build or open once into `--session NAME`, iterate in place with tiny stdin edits via `ba run - --blood` + `--preset workbench`, then save and render finals in Cycles.
2. **Reusable Linked Masters (`s.link_asset`):** Author shared assets once in `assets/<name>.blend`; link with `s.link_asset("assets/hero.blend", "Hero", true)?` for editable local overrides of the full hierarchy/collection; master edits propagate on reopen.
3. **One Continuous Scene per Beat (`s.shot`):** Keep connected cuts on one timeline and switch angles with `s.shot(baku.Shot { frame, name, camera })?` (dedicated camera per cut; `.glide()` for smooth motion).
4. **Built-in GPU Physics, `ba edit` & Farm:** `s.snow()` + `s.snow_look()`, `s.liquid(baku.Fluid { look: baku.liquid(.Water|.ArterialBlood|...), ... })` (`material: .None` for Beer-Lambert optics), `s.couple_snow_liquid(true)`, `o.hair`, `o.cloth`/`s.wardrobe`, `o.soft_body`, `ba edit` (`--project .`), and `ba farm` / `ba worker`.

## Cloud Farm

Build or open a scene in a local session, then dispatch `ba --session NAME render.sequence --provider NAME --preset PRESET --count N --cloud-only --out_dir frames`. Use `ba guide farm` for provider and worker options.

## Quick Start (Warm Incremental Loop)

```sh
ba guide                      # Single Baku guide (quickstart + capability index)
ba guide --list               # List focused sections
ba guide run                  # `ba run` flags, multi-file modules & `-- key=val` args
ba guide js                   # JavaScript, bpy and macros
ba guide edit                 # Video/MP4, contact sheets, multi-stem audio, mastering & inspect
ba guide shape                # Modeling, LODs, UVs, vertex colors & attributes
ba guide materials            # PBR materials, slots, images, UDIMs & packed saves
ba guide shaders              # MatGraph Cycles shader nodes & wiring
ba guide bake                 # `ba bake`, `ba bake.maps`, `ba bake.snow` & lightmaps
ba guide snow                 # GPU MPM snow, snow-liquid coupling & cache
ba guide fluid                # GPU APIC/FLIP fluids, smoke, rain & optics
ba guide scene                # Cameras, lights, animation, cloth/rigid & rendering
ba guide qa                   # Spatial QA, clearances, contact sheets & BA1xx-BA5xx errors
ba commands | ba search <q>   # Full CLI/MCP command index
ba describe <cmd> [--full]    # Command signature, schema & examples
```

## Quick start (single-command loop)

```blood
// shot/main.blood (sibling .blood files like robot.blood / lib.blood compile together)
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
ba run - --blood --session s01 --preset workbench --render check.png <<'EOF'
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

## Key conventions

- **4-step loop:** Build/edit in Blood -> render fast preview or `--views` contact sheet -> inspect image + `qa` -> refine in-place on `--session NAME`.
- **Multi-file modules:** Pass `ba run shot/main.blood` or `ba run ./shot/`; sibling `.blood` modules are compiled and cache-hashed automatically (no wrapper build scripts).
- **Typed CLI args (zero recompile):** Pass `-- beat=2 spp=96 out=b2`, `-- --beat 2`, or `--arg k=v`. Read with `baku.arg`, `arg_str`, `arg_u32`, `arg_i32`, `arg_f32`, `arg_bool`.
- **Chaining & return type:** Builders return handles; bind unused results with `let _ = ...` and end `run` with `s.lint()?`.
- **Warm live edits:** Pass `--session NAME` to keep the scene and Cycles worker warm; update objects/materials/lights/cameras in place without rebuilding unrelated parts.
- **Sim memory & caching:** Pass a `cache_dir` on multi-frame snow/coupled shots to stream compact `BSNOW002` (deduped + zstd) and `BFLUID01` frames to disk with flat RAM (`BAKU_SIM_RAM_BUDGET_MB`, default 512 MiB). Without `cache_dir`, zero bytes are written to disk and RAM stays bounded.
- **Video, sheets & audio — use `ba edit` only:** Assemble PNG/EXR sequences to MP4 (`conform`/`build`), compose labeled contact sheets (`sheet`), mix stems with ducking (`stem set`/`remove`), master loudness (`master --lufs -16 --true-peak -1.5`), and inspect/verify (`inspect --audio/--mix/--meter`, `verify --stems`). Never call external video/audio CLI tools.
- **Real 3D contact sheets:** Render asset/shot sheets directly in Baku (`--views`, `render.contact_sheet`, `s.beats`, `ba edit sheet`); use `--rulers` for orthographic meter scales.
- **Clean camera lights:** Call `.hide_from_camera()` on area/rim lights that cross the frame; check `s.lint()` and `qa` after edits.
- **Exact SDK signatures:** Read `references/*.md` (geometry, materials, shader, lighting, fluid, dynamics, characters, diagnosis) or `bindings/blood/*.blood`.

## Capabilities

| Area | Commands / Guide |
| --- | --- |
| Scripting | `ba run <file.blood\|dir/> [-- k=v]`, `ba program.run` (`ba guide run`) |
| JavaScript | `ba script`, `script.run`, `ba run scene.js`, `ba macro` ([bpy reference](references/js.md)) |
| Video & audio | `ba edit conform \| build \| sheet \| stem set \| master \| overlay set \| take pick \| inspect \| verify \| export` (`ba guide edit`) |
| Textures & bake | `ba texture`, `ba bake`, `ba bake.maps`, `ba bake.snow`, `ba bake.physics` (`ba guide bake`) |
| Physics (GPU) | `s.snow`, `s.blood_jet`/`s.liquid`/`s.vdb_smoke`, `s.couple_snow_liquid`, `ba fluid`, `ba cloth`, `ba rigid`, `ba softbody` (`ba guide snow`, `fluid`) |
| Shaders & rig | `s.graph(...)` (`ba guide shaders`), armature/pose/IK (`ba guide rig`) |
| Assets | `--in file.{blend,glb,gltf}`, `ba asset.import`, `ba asset.export`, `ba export.glb` (`ba guide assets`) |
| Farm & jobs | `ba farm`, `ba worker`, `ba status`, `ba job.wait` |
| QA & diff | `ba lint`, `ba image stats\|diff`, `ba spatial.clearance\|section`, `ba camera.fit`, `ba snapshot.save\|restore` (`ba guide qa`) |
| MCP | `ba mcp [--session NAME] [--edit DIR]` |
