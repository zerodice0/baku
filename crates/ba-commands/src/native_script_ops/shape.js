// Adapter for shape/api.js. The only scene state here is a view of RNA; the
// shape arena holds temporary solids and publishes them to the document engine.
const { data: D, context: C, ops } = bpy;
const __call = (cmd, args) => {
    if (cmd === "shape") return kernel(args);
    if (cmd === "studio.image") {
        const image = ops.image.open({ filepath: args.path });
        if (image && image.has("FINISHED")) {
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
const __flush = () => {};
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
function __writeShapeKeys(keys, frame, interpolation) {
    let name, owner, action;
    for (const [next, path, axis, value] of keys) {
        if (name !== next) {
            name = next;
            owner = D.objects.get(name);
            const animation = owner.animation_data ?? owner.animation_data_create();
            action = animation.action;
            if (!action) {
                action = D.actions.new(`${name}Action`);
                animation.action = action;
            }
        }
        const curve = action.fcurve_ensure_for_datablock(owner, path, {index:axis});
        const key = curve.keyframe_points.insert(frame, value);
        key.interpolation = interpolation;
    }
}
function wrapCamera(data) {
    return {
        name: data.name,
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
        case "objects": {
            const ob = D.objects.new(rec.name,D.meshes.get(rec.data));
            C.collection.objects.link(ob);
            const row = wrapObject(ob);
            row.location=rec.location; row.rotation=rec.rotation; row.scale=rec.scale;
            row.material=rec.material; row.shapeAnchors=rec.shapeAnchors;
            return;
        }
        case "worlds": {
            const w = D.worlds.new(rec.name);
            if (rec.use_nodes) w.use_nodes = true;
            if (rec.color) w.color = rec.color.slice(0,3);
            Object.defineProperty(rec,"tree",{set(v) { applyTree(w,v); }});
            return;
        }
        default: throw new TypeError("This shape row is not backed by an RNA collection");
    }
}
const state = {
    get objects() { return rows(D.objects,"objects",wrapObject); },
    get materials() { return rows(D.materials,"materials",m=>({name:m.name,shape_sig:m.get("_baku_shape_sig",null)})); },
    get meshes() { return rows(D.meshes,"meshes"); },
    get cameras() { return rows(D.cameras,"cameras",wrapCamera); },
    get collections() { return rows(D.collections,"collections"); },
    get worlds() { return rows(D.worlds,"worlds",wrapWorld); },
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
    else { own(data,"energy",opts.energy); own(data,"color",opts.color); own(data,"size",opts.size); }
    const ob=D.objects.new(opts.name,data);
    C.collection.objects.link(ob);
    ob.location=opts.location; ob.rotation_euler=opts.rotation;
    return {object:ob.name};
}
function supportedBindings(prefix, bindings, supported) {
    const api = {};
    for (const name of Object.keys(bindings)) {
        if (Object.hasOwn(supported, name)) {
            Object.defineProperty(api, name, {enumerable:true,value:supported[name]});
        } else {
            Object.defineProperty(api, name, {enumerable:true,get:()=>requireNative(prefix + "." + name)});
        }
    }
    return Object.freeze(api);
}
function shapeBindings() {
    return supportedBindings("ba.shape", __shapeApi, {
        ...__builders,
        sketch: __sketch, spline: __spline, bezier: __bezier, path: __path, stack: __stack,
        V: __V, seq: __seq, lerp: __lerp, clamp: __clamp, smoothstep: __smoothstep,
        cm: __cm, mm: __mm, deg: __deg, rad: __rad, rgb: __rgb, linear: __linear,
        mat: __shapeMat, inst: __shapeInst, import: __import, compare: __compare, qa: __qa, clearance: __clearance,
        _exactClearance: __exactClearance, _exactOverlaps: __exactOverlaps, _surfaces: __shapeApi._surfaces,
        _setRes: __shapeApi._setRes,
        doc: supportedBindings("ba.shape.doc", __doc, {
            list: __doc.list, has: __doc.has, get: __doc.get, toShape: __doc.toShape,
            bounds: __doc.bounds, import: __doc.import, info: __doc.info,
        }),
    });
}
