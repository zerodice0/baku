// The native stage's `ba.<namespace>.<name>` calls that are not session commands,
// over this run's bpy. Keys are the names the native stage accepted.
const { data: D, context: C, ops } = bpy;
const PRIMITIVES = ["cube", "uv_sphere", "ico_sphere", "cylinder", "cone", "torus", "plane", "grid"];
const TRANSFORM = ["name", "location", "rotation", "rotation_euler", "scale"];

const unsupported = what => { throw new TypeError(what + " is not implemented by the daemon"); };
const only = (path, opts, keys) => {
    for (const key of Object.keys(opts)) if (!keys.includes(key)) unsupported(path + "." + key);
};
const array = value => value && !Array.isArray(value) && typeof value === "object" ? Array.from(value) : value;
const byName = name => {
    const object = D.objects.get(name);
    if (!object) throw new Error("unknown object: " + name);
    return object;
};
const materialNamed = name => {
    const material = D.materials.get(name);
    if (!material) throw new Error("unknown material");
    return material;
};
const rename = (object, name) => {
    object.name = name;
    if (object.data) object.data.name = object.name;
};

// Per triangle corner, as the native reply listed them.
const triangleUvs = (mesh, layer) => {
    const uvs = [], at = index => Array.from(layer.data[index].uv);
    for (const polygon of mesh.polygons) {
        const first = polygon.loop_start;
        for (let i = 1; i + 1 < polygon.loop_total; i++) uvs.push(at(first), at(first + i), at(first + i + 1));
    }
    return uvs;
};

function primitive(shape) {
    const path = "ba.mesh." + shape;
    return (opts = {}, ...extra) => {
        if (extra.length) unsupported(path + " context override");
        const { name, material, rings, segments, rotation_euler, calc_uvs, generate_uvs, ...args } = opts;
        if (rings !== undefined) args.ring_count ??= rings;
        if (segments !== undefined) args[shape === "cylinder" || shape === "cone" ? "vertices" : "segments"] ??= segments;
        if (rotation_euler !== undefined) args.rotation ??= rotation_euler;
        if (calc_uvs === false || generate_uvs === false) args[shape === "torus" ? "generate_uvs" : "calc_uvs"] = false;
        for (const key of ["location", "rotation", "scale"]) if (args[key] !== undefined) args[key] = array(args[key]);
        const slot = material == null ? null : materialNamed(material);
        ops.mesh["primitive_" + shape + "_add"](args);
        const object = C.object, mesh = object.data;
        if (name !== undefined) rename(object, name);
        if (slot) mesh.materials.append(slot);
        let triangles = 0;
        for (const polygon of mesh.polygons) triangles += polygon.loop_total - 2;
        const result = { object: object.name, mesh: mesh.name, vertices: mesh.vertices.length, triangles };
        const layer = mesh.uv_layers.active;
        if (layer) {
            result.uv_name = layer.name;
            Object.defineProperty(result, "uvs", { enumerable: true, get: () => triangleUvs(mesh, layer) });
        }
        return result;
    };
}

function add(operator, opts, args, defaultName) {
    for (const key of ["location", "scale"]) if (opts[key] !== undefined) args[key] = array(opts[key]);
    const rotation = opts.rotation ?? opts.rotation_euler;
    if (rotation !== undefined) args.rotation = array(rotation);
    const { scale, ...placed } = args;
    ops.object[operator](placed);
    const object = C.object;
    const name = opts.name ?? defaultName;
    if (name !== undefined) rename(object, name);
    if (scale !== undefined) object.scale = scale;
    return object;
}

const calls = {
    "camera.add": (opts = {}) => {
        only("ba.camera.add", opts, [...TRANSFORM, "lens"]);
        const camera = add("camera_add", opts, {});
        if (opts.lens != null) camera.data.lens = opts.lens;
        if (!C.scene.camera) C.scene.camera = camera;
        return { object: camera.name };
    },
    "camera.frame": (...args) => api.shape.frame(...args),
    "light.add": (given = {}) => {
        const opts = { energy: 1000, ...given };
        only("ba.light.add", opts, [...TRANSFORM, "type", "energy", "size", "color"]);
        const type = (opts.type || "POINT").toUpperCase();
        const light = add("light_add", opts, { type }, "Light");
        const data = light.data;
        data.energy = opts.energy;
        if (opts.color != null) data.color = array(opts.color);
        if (opts.size != null) {
            if (type === "SUN") data.angle = opts.size;
            else if (type === "AREA") data.size = data.size_y = opts.size;
            else data.shadow_soft_size = opts.size;
        }
        return { object: light.name };
    },
    "material.create": (opts = {}) => {
        only("ba.material.create", opts, ["name", "base_color", "roughness", "metallic", "noise_scale",
            "bump_strength", "emission_color", "emission_strength", "transmission"]);
        const name = opts.name ?? "Material";
        if (D.materials.get(name)) throw new Error("duplicate material");
        const material = D.materials.new(name);
        material.use_nodes = true;
        const tree = material.node_tree, shader = tree.nodes.get("Principled BSDF");
        const rgba = value => { const c = Array.from(value); return c.length === 3 ? [...c, 1] : c; };
        const color = rgba(opts.base_color ?? [0.8, 0.8, 0.8, 1]);
        material.diffuse_color = color;
        const set = (input, value) => { if (value !== undefined) shader.inputs.get(input).default_value = value; };
        set("Base Color", color);
        set("Roughness", material.roughness = opts.roughness ?? 0.5);
        set("Metallic", material.metallic = opts.metallic ?? 0);
        set("Emission Color", opts.emission_color && rgba(opts.emission_color));
        set("Emission Strength", opts.emission_strength);
        set("Transmission Weight", opts.transmission);
        if (opts.bump_strength > 0) {
            const noise = tree.nodes.new("ShaderNodeTexNoise"), bump = tree.nodes.new("ShaderNodeBump");
            noise.inputs.get("Scale").default_value = opts.noise_scale ?? 5;
            bump.inputs.get("Strength").default_value = opts.bump_strength;
            tree.links.new(noise.outputs.get("Fac"), bump.inputs.get("Height"));
            tree.links.new(bump.outputs.get("Normal"), shader.inputs.get("Normal"));
        }
        return { name: material.name };
    },
    // Operators that save or replace the session's document. A script runs no confirmation
    // dialog, so check_existing and load_ui have nothing to do.
    "ops.wm.save_as_mainfile": (opts = {}) => {
        only("bpy.ops.wm.save_as_mainfile", opts, ["filepath", "check_existing", "copy", "compress"]);
        api.session.save({ path: opts.filepath, copy: opts.copy ?? false, compress: opts.compress ?? false });
        return ["FINISHED"];
    },
    "ops.wm.save_mainfile": (opts = {}) => {
        only("bpy.ops.wm.save_mainfile", opts, ["filepath", "check_existing", "compress"]);
        const path = opts.filepath || D.filepath;
        if (!path) throw new Error("bpy.ops.wm.save_mainfile: the file was never saved; pass filepath");
        api.session.save({ path, compress: opts.compress ?? false });
        return ["FINISHED"];
    },
    "ops.wm.open_mainfile": (opts = {}) => {
        only("bpy.ops.wm.open_mainfile", opts, ["filepath", "load_ui"]);
        api.session.open({ path: opts.filepath });
        return ["FINISHED"];
    },
    // The factory scene here is empty, with or without use_empty.
    "ops.wm.read_homefile": (opts = {}) => {
        only("bpy.ops.wm.read_homefile", opts, ["use_empty", "load_ui"]);
        api.session.reset();
        return ["FINISHED"];
    },
    "ops.wm.read_factory_settings": (opts = {}) => {
        only("bpy.ops.wm.read_factory_settings", opts, ["use_empty"]);
        api.session.reset();
        return ["FINISHED"];
    },
    "object.remove": (opts = {}) => {
        only("ba.object.remove", opts, ["object"]);
        D.objects.remove(byName(opts.object), { do_unlink: true });
        return {};
    },
    "object.transform": (opts = {}) => {
        only("ba.object.transform", opts, ["object", ...TRANSFORM, "material"]);
        const object = byName(opts.object);
        const slot = opts.material == null ? null : materialNamed(opts.material);
        if (opts.name !== undefined) object.name = opts.name;
        if (opts.location !== undefined) object.location = array(opts.location);
        const rotation = opts.rotation_euler ?? opts.rotation;
        if (rotation !== undefined) object.rotation_euler = array(rotation);
        if (opts.scale !== undefined) object.scale = array(opts.scale);
        if ("material" in opts) {
            if (slot && object.data.materials.length === 0) object.data.materials.append(slot);
            else object.active_material = slot;
        }
        return { object: object.name };
    },
};
for (const shape of PRIMITIVES) {
    calls["mesh." + shape] = calls["mesh.primitive_" + shape + "_add"] = primitive(shape);
}
return calls;
