// Adapter for shape/api.js. The only scene state here is a view of RNA; the
// shape arena holds temporary solids and publishes them to the document engine.
const { data: D, context: C, ops } = bpy;
const __liveShapeDocument = true;
const __call = (cmd, args) => {
    if (cmd === "shape") return kernel(args);
    if (cmd === "studio.image") {
        const image = ops.image.open({ filepath: args.path });
        if (image.includes("FINISHED")) {
            const name = args.path.replace(/\\/g, "/").split("/").pop();
            return { name: D.images.get(name)?.name ?? name };
        }
        throw new Error("error[BA105]: cannot load image '" + args.path + "'");
    }
    throw new TypeError("Unknown shape host operation '" + cmd + "'");
};
const call = (cmd, args) => {
    let fn = ba;
    for (const name of cmd.split(".")) fn = fn[name];
    return fn(args);
};
const drain = () => {};
const changed = () => {};
let pendingPose = false;
const __flush = () => {
    if (!pendingPose) return;
    kernel({kind:"flush_poses"});
    pendingPose = false;
};
const materialDefaults = () => ({});
const recordCollections = new WeakMap();
const rows = (items, type, wrap) => {
    const result = Array.from(items, wrap ?? (ob => ob));
    recordCollections.set(result, type);
    return result;
};
const own = (ob, key, value) => {
    if (value === undefined) return;
    ob[key] = value;
};
function socket(sockets, name, index) {
    const indexed = sockets[index];
    if (indexed?.name === name) return indexed;
    return sockets.get(name);
}
function applyTree(owner, graph) {
    owner.use_nodes = true;
    const tree = owner.node_tree;
    tree.nodes.clear();
    const nodes = new Map();
    for (const record of graph.nodes) {
        const node = tree.nodes.new(record.type);
        nodes.set(record.id, node);
        for (const [key, value] of Object.entries(record.props)) {
            if (key === "default_value" && node.outputs.length) node.outputs[0].default_value = value;
            else if (key in node) node[key] = value;
        }
        for (let i = 0; i < record.inputs.length; i++) {
            const input = record.inputs[i];
            const target = socket(node.inputs, input.name, i);
            if (target && input.value !== undefined && "default_value" in target) target.default_value = input.value;
        }
        if (record.image) node.image = D.images.get(record.image);
        if (record.ramp) {
            const ramp = node.color_ramp;
            ramp.interpolation = record.ramp.interpolation;
            ramp.color_mode = record.ramp.color_mode;
            const elements = ramp.elements;
            const specs = record.ramp.elements;
            elements[0].color = specs[0].color;
            elements[0].position = specs[0].position;
            elements[1].color = specs[specs.length - 1].color;
            elements[1].position = specs[specs.length - 1].position;
            for (let i = 1; i + 1 < specs.length; i++) elements.new(specs[i].position).color = specs[i].color;
        }
    }
    for (const link of graph.links) {
        const out = socket(nodes.get(link.from).outputs, link.out, link.out_index);
        const input = socket(nodes.get(link.to).inputs, link.input, link.input_index);
        if (!out || !input) throw new TypeError("Cannot link shape shader sockets '" + link.out + "' and '" + link.input + "'");
        tree.links.new(out, input);
    }
}
function wrapObject(ob) {
    return {
        get name() { return ob.name; }, get type() { return ob.type; },
        get data() { return ob.data?.name; }, set data(n) { ob.data = D.meshes.get(n); },
        get location() { return Array.from(ob.location); }, set location(v) { ob.location = v; },
        get rotation() { return Array.from(ob.rotation_euler); }, set rotation(v) { ob.rotation_euler = v; },
        get scale() { return Array.from(ob.scale); }, set scale(v) { ob.scale = v; },
        get smooth() { return ob.get("_baku_smooth", false); },
        set smooth(v) { if (ob.get("_baku_smooth", null) !== v) { kernel({kind:"smooth",name:ob.name,value:v}); ob["_baku_smooth"]=v; } },
        get angle() { return ob.get("_baku_smooth_angle", undefined); }, set angle(v) { ob["_baku_smooth_angle"]=v; },
        get shapeAnchors() { return JSON.parse(ob.get("_baku_anchors", "{}")); },
        set shapeAnchors(v) { if (Object.keys(v).length || ob.get("_baku_anchors",null) !== null) ob["_baku_anchors"]=JSON.stringify(v); },
        get linked() { return !ob.hide_render; }, set linked(v) { ob.hide_render = !v; ob.hide_viewport = !v; },
        get collections() { return Array.from(ob.users_collection,c=>c.name); },
        set collections(v) { for (const name of v) D.collections.get(name)?.objects.link(ob); },
        get material() { return ob.material_slots[0]?.material?.name ?? null; },
        set material(v) {
            if (v === this.material) return;
            const material = v === null ? null : D.materials.get(v);
            if (ob.material_slots.length) { ob.material_slots[0].material = material; }
            else if (material) ob.data.materials.append(material);
        },
        get studioRig() { return ob.get("_baku_studio_rig", false); }, set studioRig(v) { ob["_baku_studio_rig"]=v; },
        get studioView() { return ob.get("_baku_studio_view", false); }, set studioView(v) { ob["_baku_studio_view"]=v; },
        get isDecal() { return ob.get("_baku_decal", false); }, set isDecal(v) { ob["_baku_decal"]=v; },
        get isCloth() { return ob.get("_baku_cloth", false); }, set isCloth(v) { ob["_baku_cloth"]=v; },
        get isRuler() { return ob.get("_baku_ruler", false); }, set isRuler(v) { ob["_baku_ruler"]=v; },
        get hide_render() { return ob.hide_render; }, set hide_render(v) { ob.hide_render = v; },
        get hide_camera() { return !ob.visible_camera; }, set hide_camera(v) { ob.visible_camera = !v; },
        set shapeParent(v) { ob.parent = D.objects.get(typeof v === "string" ? v : v.name); },
    };
}
function findObject(name) {
    const ob = D.objects.get(name);
    return ob ? wrapObject(ob) : undefined;
}
function registerMesh(name) { return findObject(name); }
// Host hooks of the shared API: one call per write, without listing the scene.
function __publishShapePart(shape, name, replace, material) {
    const part = {
        material, smooth: shape.angle !== null,
        angle: shape.angle === null ? null : shape.angle * Math.PI / 180,
        anchors: JSON.stringify(shape.anchors), anchorKeys: Object.keys(shape.anchors).length,
    };
    return kernel({ kind: "commit", id: shape.id, name, replace, part }).object;
}
function __newShapeInstances(proto) {
    const anchors = proto.shapeAnchors ?? {};
    const fields = { anchors: JSON.stringify(anchors), anchorKeys: Object.keys(anchors).length };
    let rows = [];
    return {
        add(name, location, rotation, scale, material) {
            rows.push({ name, location, rotation, scale, material, ...fields });
        },
        flush() {
            if (!rows.length) return;
            kernel({ kind: "instances", proto: proto.name, rows });
            rows = [];
        },
    };
}
function __appendRnaObject(rec) {
    const ob = D.objects.new(rec.name,D.meshes.get(rec.data));
    C.collection.objects.link(ob);
    const row = wrapObject(ob);
    row.location=rec.location; row.rotation=rec.rotation; row.scale=rec.scale;
    row.material=rec.material; row.shapeAnchors=rec.shapeAnchors;
}
function __uniqueRnaName(name) {
    if (!D.objects.get(name)) return name;
    let i = 1;
    while (D.objects.get(`${name}.${String(i).padStart(3,"0")}`)) ++i;
    return `${name}.${String(i).padStart(3,"0")}`;
}
function __armatureRow(ob) {
    return {
        name:ob.name, bones:Array.from(ob.data.bones,b=>({
            name:b.name, head:Array.from(b.head_local), tail:Array.from(b.tail_local),
            parent:b.parent?.name ?? null,
        }))
    };
}
function __findRnaArmature(name) {
    const ob = name === undefined ? null : D.objects.get(name);
    return ob?.type === "ARMATURE" ? __armatureRow(ob) : undefined;
}
function __taggedRnaObjects(view, ruler) {
    const keys = [...(view ? ["_baku_studio_view"] : []), ...(ruler ? ["_baku_ruler"] : [])];
    return kernel({ kind: "tagged", keys }).map(findObject);
}
function __publishShapeImport(result, opts) {
    const names = result.parts.map(item => {
        const row = findObject(item.name);
        if (!opts.keepStudioGround && /^Studio Ground(\.\d+)?$/.test(item.name)) row.studioRig = true;
        return item.name;
    });
    return {...result,names};
}
function remove(row) { D.objects.remove(D.objects.get(row.name),{do_unlink:true}); }
function find(items, name) { return items.find(o => o.name === name); }
function unique(items, name) {
    if (!find(items,name)) return name;
    let i = 1;
    while (find(items,`${name}.${String(i).padStart(3,"0")}`)) ++i;
    return `${name}.${String(i).padStart(3,"0")}`;
}
function __shapeKeyTarget(owner, path) {
    const bone = /^pose\.bones\[(.*)\]\.(.+)$/.exec(path);
    return bone ? [owner.pose.bones.get(JSON.parse(bone[1])), bone[2]] : [owner,path];
}

function __shapeKeyRecord(owner, action) {
    const stored = owner.get("_baku_shape_keys",null);
    if (!stored) return null;
    const record = JSON.parse(stored);
    return record.action === action.name ? record : null;
}

function __writeShapeKeys(keys, frame, interpolation) {
    let name, owner, action, record, dirty;
    const save = () => { if (dirty) owner["_baku_shape_keys"] = JSON.stringify(record); };
    for (const [next, path, axis, value] of keys) {
        if (name !== next) {
            save();
            name = next;
            owner = D.objects.get(name);
            const animation = owner.animation_data ?? owner.animation_data_create();
            action = animation.action;
            if (!action) {
                action = D.actions.new(`${name}Action`);
                animation.action = action;
            }
            record = __shapeKeyRecord(owner,action) ?? {action:action.name,channels:{}};
            dirty = false;
        }
        if (axis === 0 && path.endsWith("rotation_euler")) {
            const [target] = __shapeKeyTarget(owner,path);
            if (target.rotation_mode === "QUATERNION" || target.rotation_mode === "AXIS_ANGLE")
                target.rotation_mode = "XYZ";
        }
        const curve = action.fcurve_ensure_for_datablock(owner, path, {index:axis});
        const key = curve.keyframe_points.insert(frame, value);
        key.interpolation = interpolation;
        const mask = record.channels[path] ?? 0;
        if (!(mask & (1 << axis))) {
            record.channels[path] = mask | (1 << axis);
            dirty = true;
        }
    }
    save();
}

function* __shapeFCurves(owner) {
    const animation = owner?.animation_data, action = animation?.action;
    if (!action) return;
    const record = __shapeKeyRecord(owner,action);
    if (!record) return;
    const slot = animation.action_slot;
    for (const layer of action.layers) {
        for (const strip of layer.strips) {
            const curves = strip.channelbag(slot)?.fcurves;
            if (!curves) continue;
            for (const [path, mask] of Object.entries(record.channels)) {
                for (let i = 0; i < 3; i++) if (mask & (1 << i)) {
                    const curve = curves.find(path,{index:i});
                    if (curve) yield [curves,curve,path,i];
                }
            }
        }
    }
}

function __clearShapeKeys(target) {
    const owners = target ? [D.objects.get(typeof target === "string" ? target : target.name)] : D.objects;
    for (const owner of owners) {
        for (const [curves,curve] of __shapeFCurves(owner)) curves.remove(curve);
        if (owner?.get("_baku_shape_keys",null)) delete owner["_baku_shape_keys"];
    }
}

function __evalShapeFrame(frame) {
    let touched = false;
    for (const owner of D.objects) {
        let saved = false;
        for (const [,curve,path,axis] of __shapeFCurves(owner)) {
            const points = curve.keyframe_points;
            const value = __evalShapeCurve(points.length,i => {
                const key = points[i], [frame,value] = key.co;
                return {frame,value,interpolation:key.interpolation};
            },frame);
            if (value === null) continue;
            const [target, property] = __shapeKeyTarget(owner,path);
            if (!target) continue;
            // A shape query without a flush still sees the previous document pose,
            // while a bpy read sees the sampled channels immediately.
            if (!saved && owner.type === "MESH") {
                kernel({kind:"remember_pose",name:owner.name});
                pendingPose = saved = true;
            }
            target[property][axis] = value;
            touched = true;
        }
    }
    if (touched) {
        const whole = Math.floor(frame);
        C.scene.frame_set(whole,{subframe:frame-whole});
    }
    return touched;
}

function __writeShapeRig(spec, at) {
    const active = C.view_layer.objects.active;
    const mode = active?.mode ?? "OBJECT";
    let object = D.objects.get(spec.name);
    if (object && object.type !== "ARMATURE")
        throw __shapeErr("BA201", `object '${spec.name}' is not an armature`);
    if (mode !== "OBJECT") ops.object.mode_set({mode:"OBJECT"});
    try {
        if (!object) {
            object = D.objects.new(spec.name,D.armatures.new(spec.name));
            C.collection.objects.link(object);
        }
        object.location = at;
        C.view_layer.objects.active = object;
        ops.object.mode_set({mode:"EDIT"});
        try {
            const bones = object.data.edit_bones;
            for (const name of bones.keys()) bones.remove(bones.get(name));
            for (const row of spec.bones) {
                const bone = bones.new(row.name);
                bone.head = row.head;
                bone.tail = row.tail;
                bone.roll = row.roll;
                if (row.parent) bone.parent = bones.get(row.parent);
                if (row.connect !== undefined) bone.use_connect = row.connect;
                if (row.deform !== undefined) bone.use_deform = row.deform;
            }
        } finally {
            ops.object.mode_set({mode:"OBJECT"});
        }
        for (const bone of object.pose.bones) bone.rotation_mode = "XYZ";
    } finally {
        C.view_layer.objects.active = active;
        if (mode !== "OBJECT") ops.object.mode_set({mode});
    }
}

function __writeShapeConstraint(name, entry) {
    const bone = D.objects.get(name).pose.bones.get(entry.bone);
    const constraint = bone.constraints.new(entry.type);
    constraint.name = entry.name;
    constraint.influence = entry.influence;
    for (const [key,value] of Object.entries(entry)) {
        if (key === "target" || key === "pole_target") {
            if (value) constraint[key] = D.objects.get(value);
        } else if (key === "flag") {
            for (let i = 0; i < 3; i++) constraint[`use_limit_${"xyz"[i]}`] = !!(value & (1 << i));
        } else if (key === "chain_length") {
            constraint.chain_count = value;
        } else if (key === "subtarget" || key === "pole_subtarget") {
            if (value) constraint[key] = value;
        } else if (key !== "bone" && key !== "name" && key !== "influence" && key !== "type") {
            const limits = /^(x|y|z)(min|max)$/.exec(key);
            constraint[limits ? `${limits[2]}_${limits[1]}` : key] = value;
        }
    }
}

function __writeShapePose(name, bn, pose, patch) {
    const bone = D.objects.get(name).pose.bones.get(bn);
    if (patch.rot) bone.rotation_euler = pose.eul;
    if (patch.loc || patch.at) bone.location = pose.loc;
    if (patch.scale) bone.scale = pose.scale;
}

function wrapCamera(data) {
    return {
        name: data.name,
        set clip_start(value) { data.clip_start = value; },
        set clip_end(value) { data.clip_end = value; },
        set dof(settings) {
            for (const [key, value] of Object.entries(settings)) {
                data.dof[key] = key === "focus_object" && value !== null ? D.objects.get(value) : value;
            }
        },
    };
}
function wrapWorld(world) {
    return {
        name: world.name,
        get use_nodes() { return world.use_nodes; }, set use_nodes(v) { world.use_nodes = v; },
        set color(v) { world.color = v.slice(0,3); },
        set tree(v) { applyTree(world,v); },
    };
}
function append(items, rec) {
    switch (recordCollections.get(items)) {
        case "materials": {
            const m = D.materials.new(rec.name);
            own(m,"diffuse_color",rec.diffuse_color);
            own(m,"metallic",rec.metallic);
            own(m,"roughness",rec.roughness);
            own(m,"displacement_method",rec.displacement_method?.toUpperCase());
            if (rec.shape_sig) m["_baku_shape_sig"]=rec.shape_sig;
            if (rec.tree) applyTree(m,rec.tree);
            return;
        }
        case "worlds": {
            const w = D.worlds.new(rec.name);
            if (rec.use_nodes) w.use_nodes = true;
            if (rec.color) w.color = rec.color.slice(0,3);
            Object.defineProperty(rec,"tree",{set(v) { applyTree(w,v); }});
            Object.defineProperty(rec,"color",{set(v) { w.color=v.slice(0,3); }});
            return;
        }
        default: throw new TypeError("This shape row is not backed by an RNA collection");
    }
}
const state = {
    get armatures() {
        return Array.from(D.objects).filter(o=>o.type === "ARMATURE").map(__armatureRow);
    },
    get objects() { return rows(D.objects,"objects",wrapObject); },
    get materials() { return rows(D.materials,"materials",m=>({name:m.name,shape_sig:m.get("_baku_shape_sig",null)})); },
    get meshes() { return rows(D.meshes,"meshes"); },
    get cameras() { return rows(D.cameras,"cameras",wrapCamera); },
    get lights() { return rows(D.lights,"lights"); },
    get collections() { return rows(D.collections,"collections"); },
    get worlds() { return rows(D.worlds,"worlds",wrapWorld); },
    get shapeRulers() { return C.scene.get("_baku_shape_rulers",false); },
    set shapeRulers(value) { C.scene["_baku_shape_rulers"] = value; },
    get shapePhysics() { return JSON.parse(C.scene.get("_baku_shape_physics","null")); },
    set shapePhysics(value) {
        const scene = C.scene;
        if (value) scene["_baku_shape_physics"] = JSON.stringify(value);
        else if (scene.get("_baku_shape_physics",null) !== null) delete scene["_baku_shape_physics"];
        physicsDeferred = Object.values(value ?? {}).some(e=>!e.solved && (e.kind==="cloth" || e.kind==="rigid"));
        __saveShapePresentation();
    },
    get shapeGroups() { return JSON.parse(C.scene.get("_baku_shape_groups","{}")); },
    set shapeGroups(value) {
        const scene = C.scene;
        if (Object.keys(value).length) scene["_baku_shape_groups"] = JSON.stringify(value);
        else if (scene.get("_baku_shape_groups",null) !== null) delete scene["_baku_shape_groups"];
    },
    get scene() {
        const s = C.scene;
        return {
            render:s.render, view_settings:s.view_settings,
            get camera() { return s.camera?.name ?? null; }, set camera(name) { s.camera=D.objects.get(name); },
            get world() { return s.world?.name ?? null; }, set world(name) { s.world=D.worlds.get(name); },
            get frame_start() { return s.frame_start; }, set frame_start(v) { s.frame_start=v; },
            get frame_end() { return s.frame_end; }, set frame_end(v) { s.frame_end=v; },
            get frame_current() { return s.frame_current; }, set frame_current(v) { s.frame_set(v); },
        };
    },
};
const lazyState = null;
function resetStudio() { state.shapeGroups = {}; }
function recordFor(name, type, data, transform) {
    const ob = D.objects.new(name,type === "ARMATURE" ? D.armatures.get(data) : null);
    C.collection.objects.link(ob);
    const row = wrapObject(ob);
    row.location=transform.location; row.rotation=transform.rotation; row.scale=transform.scale;
    return row;
}
function addSpecial(kind, opts) {
    const data = kind === "CAMERA" ? D.cameras.new(opts.name) : D.lights.new(opts.name,opts.type);
    if (kind === "CAMERA") { own(data,"lens",opts.lens); own(data,"type",opts.type); own(data,"ortho_scale",opts.ortho_scale); }
    else {
        own(data,"energy",opts.energy);
        own(data,"color",opts.color);
        if (opts.type === "AREA") own(data,"size",opts.size);
        else if (opts.type === "POINT") own(data,"shadow_soft_size",opts.size);
    }
    const ob=D.objects.new(opts.name,data);
    C.collection.objects.link(ob);
    ob.location=opts.location; ob.rotation_euler=opts.rotation;
    return {object:ob.name};
}
const meshFields = {
    cube({name,size,scale,location}) {
        const status = ops.mesh.primitive_cube_add({size,scale,location});
        if (!status.includes("FINISHED")) throw new Error("Cannot create a studio ground");
        const object = C.object;
        object.name = name;
        object.data.name = object.name;
        return {object:object.name};
    }
};

let presentationDeferred = false, physicsDeferred = false;
function __saveShapePresentation() {
    if (!__shapeRig && !__shapeView && !physicsDeferred) {
        if (presentationDeferred) kernel({kind:"presentation_remember",pending:null});
        presentationDeferred = false;
        return;
    }
    const focus = __shapeView?.dof?.focus;
    const target = focus instanceof __Shape ? {solid:focus.id}
        : focus?.__shapePart ? {part:focus.name} : null;
    const view = target ? {...__shapeView,dof:{...__shapeView.dof,focus:null}} : __shapeView;
    kernel({kind:"presentation_remember",pending:{
        rig:__shapeRig,view,target,resolution:__shapeTargetRes,world:__shapeWorldSet,
    }});
    presentationDeferred = true;
}

function __finishDeferredPresentation(saved) {
    if (saved) {
        __shapeRig = saved.rig;
        __shapeView = saved.view;
        __shapeTargetRes = saved.resolution;
        __shapeWorldSet = saved.world;
        const target = saved.target;
        if (target) {
            __shapeView.dof.focus = target.solid !== undefined
                ? new __Shape(target.solid) : __makePart(target.part);
        }
    }
    __shapeFinish();
    __flush();
}

