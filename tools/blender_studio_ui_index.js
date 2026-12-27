#!/usr/bin/env bun
// SPDX-License-Identifier: GPL-3.0-or-later
// Registers every interface class once, as Blender does at startup, and appends the
// facts a draw needs to choose classes without evaluating all of them.
// Run by tools/blender_studio_ui.py: bun tools/blender_studio_ui_index.js <ui directory>
import { readFileSync, appendFileSync, writeFileSync } from "node:fs";

const [ui, labelsPath] = process.argv.slice(2);
const meta = JSON.parse(readFileSync(`${ui}/rna_ui.json`, "utf8"));
function merged(name) {
    const type = meta.types[name];
    if (type === undefined) return null;
    const base = type.base === undefined ? [] : merged(type.base).properties;
    return { name: type.name, desc: type.desc, properties: [...base, ...type.properties] };
}
const runtime = readFileSync(`${ui}/runtime.js`, "utf8");
const body = runtime.slice(runtime.indexOf("// ------------------------------------------------------------------ symbols"))
    .replace(/^export \{[^}]*\};$/m, "");
const generated = readFileSync(`${ui}/bl_ui.js`, "utf8");
const run = new Function("__D", "__C", "__OPS", "__ENGINE_PATH", "__table_has", "__table_poll", "__ui_pack",
    "__ui_meta", "__ui_presets", "__mathutils", `${body}
${generated}
const index = [], labels = [], subclasses = {};
for (const cls of __registerAll()) {
    const kind = cls.__mro__.includes(__TYPES.Panel) ? "P" : cls.__mro__.includes(__TYPES.Header) ? "H"
        : cls.__mro__.includes(__TYPES.Menu) ? "M" : cls.__mro__.includes(__TYPES.UIList) ? "U" : null;
    if (kind === null) continue;
    const row = [kind, cls.bl_idname, cls.__module__];
    if (kind === "P") {
        row.push(cls.bl_space_type ?? "", cls.bl_region_type ?? "", cls.bl_parent_id ?? "", cls.bl_context ?? "",
            cls.bl_category ?? "", cls.bl_order ?? 0);
    } else if (kind === "H") {
        row.push(cls.bl_space_type ?? "", cls.bl_region_type ?? "HEADER");
    }
    index.push(row);
    for (const base of cls.__mro__.slice(1)) {
        if (base.__module__ === "bpy.types" || base.__module__ === "_bpy_types" || base.__module__ === "builtins") continue;
        const key = base.__module__ + ":" + base.__name__;
        if (!(subclasses[key] ??= []).includes(cls.__module__)) subclasses[key].push(cls.__module__);
    }
    if (cls.bl_label) labels.push(cls.bl_idname + "\t" + cls.bl_label);
}
return [index, labels, subclasses];`);
const [index, labels, subclasses] = run({}, {}, {}, {}, () => false, () => true, x => x,
    name => JSON.stringify(merged(name)), () => "[]", {});
appendFileSync(`${ui}/bl_ui.js`, `__classIndex(${JSON.stringify(index)});\n__subclassIndex(${JSON.stringify(subclasses)});\n`);
writeFileSync(labelsPath, labels.sort().join("\n") + "\n");
console.log(`${index.length} registered classes`);
