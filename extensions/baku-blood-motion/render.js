// Solved camera and render passes for Blood Motion PR 17.
import { data as D, context as C } from "bpy";
import { Matrix } from "mathutils";

function requireValue(ok, field) {
  if (!ok) throw new Error("Blood Motion: invalid " + field);
}

// Upright zero-based pixel centres. With horizontal fit Blender expresses
// BOTH shifts in units of gate width. A camera-map receipt pads symmetrically.
export function intrinsics(camera, map) {
  const cal = camera.calibration || {};
  const f = camera.focal_px ?? cal.focal_px;
  const p = camera.principal_px ?? cal.principal_px;
  const src = map && map.blender_source;
  const w = src ? src.width : camera.width, h = src ? src.height : camera.height;
  const sensor = src ? src.sensor_width_mm : (cal.sensor_width_mm ?? 36);
  requireValue([w,h,camera.width,camera.height].every(n => Number.isInteger(n) && n >= 4 && n <= 65536), "gate");
  requireValue(Number.isFinite(f) && f > 0 && Number.isFinite(sensor) && sensor >= 1 && sensor <= 100, "focal_px/sensor_width_mm");
  requireValue(Array.isArray(p) && p.length === 2 && p.every(Number.isFinite), "principal_px");
  if (map) {
    requireValue(src && src.sensor_fit === "HORIZONTAL" && src.focal_px === f &&
      camera.width + 2*src.pad_x_px === w && camera.height + 2*src.pad_y_px === h &&
      map.output_size[0] === camera.width && map.output_size[1] === camera.height, "camera-map gate");
  }
  const lens = f * sensor / w;
  requireValue(lens >= 1 && lens <= 5000, "Blender lens range");
  return {width:w, height:h, sensor_width_mm:sensor, lens_mm:lens,
    shift_x:((camera.width-1)/2 - p[0])/w, shift_y:(p[1]-(camera.height-1)/2)/w};
}

export function importCamera(camera, options = {}) {
  const {frames} = camera;
  requireValue(camera.version === 1 && (camera.schema === undefined || camera.schema === "bm.camera/1") &&
    (camera.type === undefined || camera.type === "bm.camera/1") && camera.ok !== false &&
    (camera.status === undefined || camera.status === "solved") &&
    Array.isArray(frames) && frames.length, "bm.camera/1");
  const gate = intrinsics(camera, options.map);
  const first = camera.from ?? frames[0].frame ?? 0;
  requireValue(Number.isInteger(first) && first >= -1048574 && first + frames.length <= 1048575 &&
    (camera.to === undefined || camera.to === first + frames.length), "frame range");
  // Blender cannot express a missing camera inside an F-curve without
  // inventing motion. Reject gaps before touching any datablock.
  const poses = frames.map((row,i) => {
    const m = row.camera_to_world;
    requireValue((row.frame === undefined || row.frame === first+i) && (row.valid === undefined || row.valid === true) &&
      Array.isArray(m) && m.length === 4 && m.every(r => Array.isArray(r) && r.length === 4 && r.every(Number.isFinite)) &&
      m[3][0] === 0 && m[3][1] === 0 && m[3][2] === 0 && m[3][3] === 1, "camera_to_world at frame " + (first+i));
    // Discarding scale/shear during quaternion decomposition would change
    // the solution. Accept small errors from decimal pose serialization.
    const rot = Matrix(m).to_3x3();
    requireValue(Math.abs(rot.determinant()-1) < 0.001 && m.slice(0,3).every(
      r => Math.abs(r[0]*r[0]+r[1]*r[1]+r[2]*r[2]-1) < 0.001), "non-rigid camera pose");
    const q = rot.to_quaternion().toArray();
    return {location:[m[0][3],m[1][3],m[2][3]], q};
  });
  const name = options.name || "Blood Motion";
  const data = D.cameras.new(name), ob = D.objects.new(name, data);
  const scene = C.scene, render = scene.render;
  scene.collection.objects.link(ob);
  data.sensor_fit = "HORIZONTAL";
  data.sensor_width = gate.sensor_width_mm;
  data.lens = gate.lens_mm;
  data.shift_x = gate.shift_x;
  data.shift_y = gate.shift_y;
  render.resolution_x = gate.width;
  render.resolution_y = gate.height;
  render.resolution_percentage = 100;
  render.pixel_aspect_x = 1;
  render.pixel_aspect_y = 1;
  ob.rotation_mode = "QUATERNION";
  let prev;
  for (let i=0; i<poses.length; ++i) {
    const frame = first+i;
    let q = poses[i].q;
    if (prev && q.reduce((s,x,j) => s+x*prev[j],0) < 0) q = q.map(x => -x);
    ob.location = poses[i].location;
    ob.rotation_quaternion = q;
    ob.keyframe_insert("location", {frame});
    ob.keyframe_insert("rotation_quaternion", {frame});
    prev = q;
  }
  scene.camera = ob;
  scene.frame_set(first);
  return ob;
}

// Create persistent groups named exactly as baku_ipc requests. Existing
// groups are artist overrides; never replace a receiver or authored AOV.
export function passGroup(role) {
  const existing = D.node_groups.get(role);
  if (existing) {
    requireValue(existing.bl_idname === "CompositorNodeTree", role);
    return existing;
  }
  const layer = C.view_layer;
  let socket;
  switch (role) {
    case "normal": layer.use_pass_normal = true; socket = "Normal"; break;
    case "stmap": layer.use_pass_uv = true; socket = "UV"; break;
    case "shadow_mult": layer.cycles.use_pass_shadow_catcher = true; socket = "Shadow Catcher"; break;
    case "indirect_add": layer.use_pass_diffuse_indirect = true; socket = "Diffuse Indirect"; break;
    case "matte": socket = "Alpha"; break;
    default:
      requireValue(role.startsWith("aov.") && layer.aovs.get(role.slice(4)), "AOV " + role);
      socket = role.slice(4);
  }
  const tree = D.node_groups.new(role,"CompositorNodeTree");
  tree.use_fake_user = true;
  tree.interface.new_socket("Image",{in_out:"OUTPUT",socket_type:"NodeSocketColor"});
  const layers = tree.nodes.new("CompositorNodeRLayers");
  layers.layer = layer.name;
  const out = tree.nodes.new("NodeGroupOutput");
  let color = layers.outputs.get(socket);
  requireValue(color && color.enabled, "Cycles pass " + socket);
  if (role === "normal") {
    // refract.Normal expects linear XY around 0.5, not signed XYZ.
    const op = tree.nodes.new("ShaderNodeVectorMath");
    op.operation = "MULTIPLY_ADD";
    tree.links.new(color,op.inputs[0]);
    op.inputs[1].default_value = [0.5,0.5,0.5];
    op.inputs[2].default_value = [0.5,0.5,0.5];
    color = op.outputs[0];
  }
  if (role === "stmap" || role === "indirect_add") {
    const alpha = tree.nodes.new("CompositorNodeSetAlpha");
    alpha.inputs.get("Type").default_value = "Replace Alpha";
    tree.links.new(color,alpha.inputs[0]);
    if (role === "stmap") {
      // Cycles UV is (U,V,coverage); use coverage for both B and A.
      const split = tree.nodes.new("ShaderNodeSeparateXYZ");
      tree.links.new(color,split.inputs[0]);
      tree.links.new(split.outputs[2],alpha.inputs[1]);
    } else alpha.inputs[1].default_value = 0;
    color = alpha.outputs[0];
  }
  tree.links.new(color,out.inputs[0]);
  return tree;
}

function setEXR(settings, depth) {
  settings.file_format = "OPEN_EXR";
  settings.color_mode = "RGBA";
  settings.color_depth = depth;
  settings.exr_codec = "ZIP";
}

// PR 17's live provider checks that the file is exactly the project gate.
// Keep border rendering but let Blender fill outside it for this transport.
export function prepareLive(passes = ["beauty"]) {
  const render = C.scene.render;
  for (const role of passes) {
    requireValue(["beauty","shadow_mult","indirect_add","matte"].includes(role), "live pass");
    if (role !== "beauty") passGroup(role);
  }
  render.use_crop_to_border = false;
  setEXR(render.image_settings,"16");
}

// Metal refract.Normal samples its painter layer. Unlike refract.StMap's
// high-depth src slot, #17 forbids EXR as that layer. Encode the same
// linear normal into sRGB for Metal to decode, without a film look.
export async function renderNormalLayer(frame) {
  const scene = C.scene, view = scene.view_settings, display = scene.display_settings;
  const previous = [display.display_device,view.view_transform,view.look,view.exposure,
    view.gamma,view.use_curve_mapping,scene.render.dither_intensity];
  try {
    display.display_device = "sRGB";
    view.view_transform = "Standard";
    view.look = "None";
    view.exposure = 0;
    view.gamma = 1;
    view.use_curve_mapping = false;
    scene.render.dither_intensity = 0;
    return await render("normal",frame,"PNG");
  } finally {
    display.display_device = previous[0];
    view.view_transform = previous[1];
    view.look = previous[2];
    view.exposure = previous[3];
    view.gamma = previous[4];
    view.use_curve_mapping = previous[5];
    scene.render.dither_intensity = previous[6];
  }
}

export async function renderPass(role, frame) {
  return await render(role,frame,"OPEN_EXR");
}

async function render(role, frame, file_format) {
  const s = C.scene, r = s.render, settings = r.image_settings;
  const old = s.compositing_node_group, enabled = r.use_compositing;
  const format = settings.file_format, depth = settings.color_depth, mode = settings.color_mode, codec = settings.exr_codec;
  try {
    if (role !== "beauty" && role !== "plate") {
      s.compositing_node_group = passGroup(role);
      r.use_compositing = true;
    }
    if (file_format === "OPEN_EXR") setEXR(settings,role === "stmap" ? "32" : "16");
    else settings.color_mode = "RGBA";
    return await ba.render.frame({...frame,file_format,attach:"none"});
  } finally {
    settings.exr_codec = codec;
    settings.file_format = format;
    settings.color_mode = mode;
    settings.color_depth = depth;
    s.compositing_node_group = old;
    r.use_compositing = enabled;
  }
}

// One sequence manifest per pass. take.py requires size; warp_exr.py
// rejects size and extra fields, so it gets its own strict sibling document.
export async function renderTake({range, rate, passes, render = {}, camera, events = [], audio = []}) {
  const [first,end] = range, [num,den] = rate;
  requireValue(Number.isInteger(first) && Number.isInteger(end) && first >= -1048574 && end <= 1048575 &&
    first < end && end-first <= 100000, "range");
  requireValue(Number.isInteger(num) && Number.isInteger(den) && den > 0 && den <= 1000000 &&
    num >= den && num <= 240*den, "rate");
  requireValue(passes.length && new Set(passes).size === passes.length &&
    passes.every(p => /^(beauty|plate|shadow_mult|indirect_add|matte|normal|stmap|aov\.[A-Za-z0-9_.-]+)$/.test(p) && p.length <= 63), "passes");
  const dir = fs.stat(".").path;
  const take = {schema:"baku.take/1",rate,available:range,frame_origin:first,passes:{},events,audio};
  if (camera) take.camera = {path:camera,schema:"bm.camera/1"};
  requireValue(!fs.exists("take.json"), "destination: use a fresh root");
  for (const role of passes) {
    const pattern = role + "-%d.exr", manifest = role + ".json", warp = role + ".windows.json";
    const fields = {version:1,pattern,range,frames:end-first,rate:den === 1 ? String(num) : num+"/"+den,
      render_windows:[],sha256:{}};
    const windows = [];
    requireValue(!fs.exists(manifest) && !fs.exists(warp), "existing manifest");
    for (let frame=first; frame<end; ++frame) {
      const name = role + "-" + frame + ".exr";
      requireValue(!fs.exists(name), "existing frame " + name);
      C.scene.frame_set(frame);
      const r = await renderPass(role,{...render,frame,path:dir+"/"+name});
      if (!fields.canvas) {
        fields.canvas = r.canvas;
        requireValue(fields.canvas.every(n => n <= 8192) && fields.canvas[0]*fields.canvas[1] <= 8192*4320, "warp canvas");
      }
      requireValue(fields.canvas[0] === r.canvas[0] && fields.canvas[1] === r.canvas[1], "changing gate");
      if (!take.size) take.size = [r.width,r.height];
      requireValue(take.size.every(n => n >= 16 && n <= 7680 && n%2 === 0), "take size");
      fields.render_windows.push(r.render_window);
      fields.sha256[name] = r.sha256;
      windows.push({dataWindow:r.dataWindow,displayWindow:r.displayWindow,border:r.border});
    }
    if (role !== "stmap") fs.write(warp,JSON.stringify(fields));
    const text = JSON.stringify({...fields,size:take.size,windows});
    requireValue(text.length <= 1048576, "sequence manifest over 1 MiB; split the range");
    fs.write(manifest,text);
    take.passes[role] = {sequence:{pattern,count:end-first,first_index:first,manifest}};
  }
  fs.write("take.json",JSON.stringify(take));
  return take;
}
