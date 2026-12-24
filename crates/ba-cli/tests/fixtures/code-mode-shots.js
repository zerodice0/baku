// Shot review loop: build a two-shot scene with script.run, check every shot's framing at
// its first and last frame, fix the failing ones with camera.fit, review the shots on one
// contact sheet and render the sequence as a background job.
const subject = ["Hero"]
await tools.ba.session_reset({})

// Scene: Cycles on the CPU at 320x180, 4 samples, frames 1-24.
await tools.ba.script_run({ code: `const sc = C.scene
sc.render.engine = 'CYCLES'
sc.cycles.samples = 4
sc.cycles.device = 'CPU'
sc.render.resolution_x = 320
sc.render.resolution_y = 180
sc.render.resolution_percentage = 100
sc.frame_start = 1
sc.frame_end = 24
return true` })

// Ground, Hero and a sun light.
await tools.ba.script_run({ code: `bpy.ops.mesh.primitive_plane_add({size: 20})
C.active_object.name = 'Ground'
bpy.ops.mesh.primitive_cube_add({size: 2, location: [0, 0, 1]})
C.active_object.name = 'Hero'
const sun = D.objects.new('Sun', D.lights.new('Sun', 'SUN'))
C.scene.collection.objects.link(sun)
sun.data.energy = 3
sun.rotation_euler = [40 * Math.PI / 180, 0, 30 * Math.PI / 180]
return true` })

// CamWide frames the move; CamClose starts too close, so the cube leaves its frame.
await tools.ba.script_run({ code: `const wide = D.objects.new('CamWide', D.cameras.new('CamWide'))
C.scene.collection.objects.link(wide)
wide.location = [0, -12, 4]
wide.rotation_euler = Vector([1.5, 0, 1]).sub(wide.location).to_track_quat('-Z', 'Y').to_euler()
const close = D.objects.new('CamClose', D.cameras.new('CamClose'))
C.scene.collection.objects.link(close)
close.location = [0, -4, 1.5]
close.data.lens = 70
close.rotation_euler = Vector([0, 0, 1]).sub(close.location).to_track_quat('-Z', 'Y').to_euler()
C.scene.camera = wide
C.scene.timeline_markers.new('sh010', {frame: 1}).camera = wide
C.scene.timeline_markers.new('sh020', {frame: 13}).camera = close
return true` })

// Keys go through the bpy binding: add the points, write them in bulk, update once.
const keyed = await tools.ba.script_run({ code: `const ob = D.objects.get('Hero')
ob.animation_data_create()
ob.animation_data.action = D.actions.new('HeroMove')
const fc = ob.animation_data.action.fcurve_ensure_for_datablock(ob, 'location', {index: 0})
fc.keyframe_points.add(2)
fc.keyframe_points.foreach_set('co', new Float32Array([1, 0, 24, 3]))
fc.update()
return fc.keyframe_points.length` })

const outDir = "/tmp/ba-shots-" + Date.now()
// scene.inspect's shots come from the camera-bound timeline markers.
const scene = await tools.ba.scene_inspect({})
const shots = scene.shots
const hero = await tools.ba.scene_object_inspect({ name: "Hero" })
const issues = (await tools.ba.scene_validate({})).issues ?? []
const named = (code) => issues.filter((i) => i.code === code).map((i) => i.object)
const health = { no_material: { items: named("no_material") }, invalid_drivers: { items: named("invalid_driver") } }

const framing = []
for (const shot of shots) {
  const check = async () => {
    const rows = []
    for (const frame of [shot.frame_start, shot.frame_end]) {
      const p = await tools.ba.camera_project({ camera: shot.camera, objects: subject, frame })
      const row = p.objects[0]
      rows.push({ frame, in_frame: row.in_frame, cropped: row.cropped, visible_fraction: row.visible_fraction })
    }
    return rows
  }
  const before = await check()
  const failing = before.filter((row) => !row.in_frame || row.cropped.length > 0)
  let fit = null
  if (failing.length > 0) {
    // One framing for both ends of the shot (fill applies to their union).
    fit = await tools.ba.camera_fit({ camera: shot.camera, objects: subject, frame_start: shot.frame_start, frame_end: shot.frame_end, frame_step: Math.max(1, shot.frame_end - shot.frame_start), fill: 0.5, apply: true })
  }
  framing.push({ shot: shot.name, camera: shot.camera, before, fixed: fit?.applied ?? false, after: fit ? await check() : before })
}

const sheet = await tools.ba.render_contact_sheet({ shots: true, per_shot: 2, preset: "scene", tile_width: 160, tile_height: 90, path: outDir + "/shots.png" })
const job = await tools.ba.render_sequence({ out_dir: outDir + "/seq", frame_start: 1, frame_end: 24, frame_step: 4, background: true })
const done = await tools.ba.job_wait({ job_id: job.job_id, timeout_ms: 300000 })
const status = await tools.ba.job_status({ job_id: job.job_id })
const session = await tools.ba.session_info({})

return {
  health,
  shots: shots.map((s) => `${s.name} ${s.camera} ${s.frame_start}-${s.frame_end}`),
  framing,
  contact_sheet: { path: sheet.path, tiles_rendered: sheet.cache.tiles_rendered, tiles_reused: sheet.cache.tiles_reused },
  sequence: { state: done.state, frames: done.result?.frames_rendered, out_dir: done.result?.out_dir },
  keyframes: keyed.result,
  hero: hero.type,
  session: session.session_id,
  job: status.state,
}
