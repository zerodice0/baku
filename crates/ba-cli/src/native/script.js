// Keep the native host as the only draft writer. Give every file effect a
// private numbered destination; the CLI applies path policy after execution.
return await (async (run, api) => {
    const outputs = [];
    let resets = 0;
    const group = (name, fields) => {
        const missing = key => __call("unsupported", {path:name+"."+key});
        return __items(Object.freeze(fields), missing, missing, missing);
    };
    const output = (kind, save) => (options = {}) => {
        const {path, overwrite, ...rest} = options;
        if (typeof path !== "string") throw new Error("path required");
        const result = save({...rest, path:outputs.length+"."+kind});
        const placeholders = [];
        if (kind==="blend") {
            const objects = Array.from(C.scene.objects);
            if (!objects.some(o=>o.type==="CAMERA")) placeholders.push("Camera");
            if (!objects.some(o=>o.type==="LIGHT")) placeholders.push("Light");
        }
        outputs.push({path,kind,overwrite:overwrite!==false,placeholders,resets});
        result.path = path;
        return result;
    };
    const session = group("ba.session", {
        save:output("blend", api.session.save),
        reset:options=>{
            const result=api.session.reset(options);
            resets++;
            return result;
        }
    });
    const wrapped = group("ba", {
        mesh:api.mesh, object:api.object, material:api.material,
        light:api.light, camera:api.camera, session, bulk:api.bulk,
        export:group("ba.export",{glb:output("glb",api.export.glb)})
    });
    const result = await run(wrapped);
    return {result, outputs, resets};
})(async ba=>{
