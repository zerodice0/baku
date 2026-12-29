#!/usr/bin/env python3
"""Inventory stock Blender's headless bpy surface against the daemon script host.

Run with stock Blender and an isolated Baku session, for example:
    blender -b -t 1 --factory-startup --python tools/bpy_parity.py -- \
        --workdir /path/to/scratch --ba 'ba --session bpy-parity'

Without --ba, produce the .blend, stock inventory, and Baku probe only. Run the
probe with `ba script bpy-parity.js --root WORKDIR` on a host with those files.
With --baku-result, compare that command's JSON using ordinary Python.
With --existing-fixture, reuse the saved .blend and stock inventory.
A present member is not a claim that every argument, value or effect matches.
"""

import argparse
import json
import pathlib
import shlex
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))


# Each path addresses the same Blender-authored record in the stock and Baku documents.
ROOTS = {
    "ID": ("D.objects[\"ParityMesh\"]", "Object"),
    "Object": ("D.objects[\"ParityMesh\"]", None),
    "Mesh": ("D.meshes[\"ParityMesh\"]", None),
    "MeshVertex": ("D.meshes[\"ParityMesh\"].vertices[0]", None),
    "MeshEdge": ("D.meshes[\"ParityMesh\"].edges[0]", None),
    "MeshPolygon": ("D.meshes[\"ParityMesh\"].polygons[0]", None),
    "MeshLoop": ("D.meshes[\"ParityMesh\"].loops[0]", None),
    "Curve": ("D.curves[\"ParityCurve\"]", None),
    "Spline": ("D.curves[\"ParityCurve\"].splines[0]", None),
    "SplinePoint": ("D.curves[\"ParityCurve\"].splines[0].points[0]", None),
    "BezierSplinePoint": ("D.curves[\"ParityCurve\"].splines[1].bezier_points[0]", None),
    "SurfaceCurve": ("D.curves[\"ParitySurface\"]", None),
    "TextCurve": ("D.curves[\"ParityFont\"]", None),
    "TextBox": ("D.curves[\"ParityFont\"].text_boxes[0]", None),
    "TextCharacterFormat": ("D.curves[\"ParityFont\"].body_format[0]", None),
    "Curves": ("D.hair_curves[\"ParityCurves\"]", None),
    "MetaBall": ("D.metaballs[\"ParityMeta\"]", None),
    "MetaElement": ("D.metaballs[\"ParityMeta\"].elements[0]", None),
    "Lattice": ("D.lattices[\"ParityLattice\"]", None),
    "LatticePoint": ("D.lattices[\"ParityLattice\"].points[0]", None),
    "Speaker": ("D.speakers[\"ParitySpeaker\"]", None),
    "LightProbe": ("D.lightprobes[\"ParityProbeSphere\"]", "LightProbeSphere"),
    "LightProbeSphere": ("D.lightprobes[\"ParityProbeSphere\"]", None),
    "LightProbePlane": ("D.lightprobes[\"ParityProbePlane\"]", None),
    "LightProbeVolume": ("D.lightprobes[\"ParityProbeVolume\"]", None),
    "Material": ("D.materials[\"ParityMaterial\"]", None),
    "Light": ("D.lights[\"ParityLight\"]", None),
    "Camera": ("D.cameras[\"ParityCamera\"]", None),
    "CameraBackgroundImage": ("D.cameras[\"ParityCamera\"].background_images[0]", None),
    "World": ("C.scene.world", None),
    "Scene": ("C.scene", None),
    "RenderSettings": ("C.scene.render", None),
    "ViewLayer": ("C.view_layer", None),
    "LayerCollection": ("C.view_layer.layer_collection", None),
    "Collection": ("D.collections[\"ParityCollection\"]", None),
    "Image": ("D.images[\"ParityImage\"]", None),
    "Armature": ("D.armatures[\"ParityArmature\"]", None),
    "Bone": ("D.armatures[\"ParityArmature\"].bones[0]", None),
    "PoseBone": ("D.objects[\"ParityRig\"].pose.bones[0]", None),
    "Action": ("D.actions[\"ParityAction\"]", None),
    "FCurve": ("D.actions[\"ParityAction\"].layers[0].strips[0].channelbag(D.actions[\"ParityAction\"].slots[0]).fcurves[0]", None),
    "Keyframe": ("D.actions[\"ParityAction\"].layers[0].strips[0].channelbag(D.actions[\"ParityAction\"].slots[0]).fcurves[0].keyframe_points[0]", None),
    "Key": ("D.meshes[\"ParityMesh\"].shape_keys", None),
    "ShapeKey": ("D.meshes[\"ParityMesh\"].shape_keys.key_blocks[0]", None),
    "NodeTree": ("D.node_groups[\"ParityTree\"]", None),
    "Node": ("D.node_groups[\"ParityTree\"].nodes[0]", None),
    "NodeSocket": ("D.node_groups[\"ParityTree\"].nodes[0].outputs[0]", None),
    "NodeLink": ("D.node_groups[\"ParityTree\"].links[0]", None),
    "Texture": ("D.textures[\"ParityTexture\"]", None),
    "Text": ("D.texts[\"ParityText\"]", None),
    "BlendData": ("D", None),
    "Context": ("C", None),
}

# UI-only members are classified separately; keep render and readable presentation state in scope.
UI_ONLY = {
    "Context": {"area", "region", "region_data", "screen", "space_data", "window", "window_manager", "workspace"},
    "BlendData": {"screens", "window_managers", "workspaces"},
    "Node": {"draw_buttons", "draw_buttons_ext", "draw_label"},
    "NodeSocket": {"draw", "draw_color", "draw_color_simple"},
    "NodeTree": {"draw_buttons", "draw_buttons_ext", "get_from_context"},
    "Object": {"local_view_get", "local_view_set"},
}
DEBUG_ONLY = {"unit_test_compare", "update_gpu_tag"}


def fixture(bpy):
    D, C = bpy.data, bpy.context
    col = D.collections.new("ParityCollection")
    C.scene.collection.children.link(col)
    mesh = D.meshes.new("ParityMesh")
    mesh.from_pydata([(0, 0, 0), (2, 0, 0), (0, 2, 0)], [], [(0, 1, 2)])
    ob = D.objects.new("ParityMesh", mesh)
    col.objects.link(ob)
    ob.shape_key_add(name="Basis")
    ob.asset_mark()
    ob["sample"] = 0.5
    ob.id_properties_ui("sample").update(min=0.0, max=1.0, default=0.25)
    material = D.materials.new("ParityMaterial")
    mesh.materials.append(material)
    curve = D.curves.new("ParityCurve", "CURVE")
    spline = curve.splines.new("POLY")
    spline.points.add(1)
    spline.points[0].co = (0, 0, 0, 1)
    spline.points[1].co = (3, 4, 0, 1)
    curve.splines.new("BEZIER")
    surface = D.curves.new("ParitySurface", "SURFACE")
    surface.splines.new("NURBS")
    font = D.curves.new("ParityFont", "FONT")
    meta = D.metaballs.new("ParityMeta")
    meta.elements.new()
    lattice = D.lattices.new("ParityLattice")
    speaker = D.speakers.new("ParitySpeaker")
    probes = [D.lightprobes.new("ParityProbe" + type.title(), type)
              for type in ("SPHERE", "PLANE", "VOLUME")]
    hair = D.hair_curves.new("ParityCurves")
    hair.add_curves([2])
    hair.use_fake_user = True
    for data in (curve, surface, font, meta, lattice, speaker, *probes,
                 D.lights.new("ParityLight", "POINT"), D.cameras.new("ParityCamera")):
        col.objects.link(D.objects.new(data.name, data))
    image = D.images.new("ParityImage", 2, 2)
    image.use_fake_user = True
    D.cameras["ParityCamera"].background_images.new().image = image
    texture = D.textures.new("ParityTexture", "IMAGE")
    texture.image = image
    texture.use_fake_user = True
    armature = D.armatures.new("ParityArmature")
    rig = D.objects.new("ParityRig", armature)
    col.objects.link(rig)
    C.view_layer.objects.active = rig
    rig.select_set(True)
    bpy.ops.object.mode_set(mode="EDIT")
    bone = armature.edit_bones.new("ParityBone")
    bone.tail = (0, 0, 2)
    bpy.ops.object.mode_set(mode="OBJECT")
    constraint_rig = D.objects.new("ParityConstraintRig", armature)
    col.objects.link(constraint_rig)
    roots = dict(ROOTS)
    path = 'D.objects["ParityConstraintRig"].pose.bones[0].constraints'
    bpy.context.view_layer.update()
    constraints = constraint_rig.pose.bones[0].constraints
    constraint_types = bpy.types.Constraint.bl_rna.properties["type"].enum_items
    for value in constraint_types:
        if not value.identifier:
            continue
        constraint = constraints.new(type=value.identifier)
        name = constraint.bl_rna.identifier
        constraint.name = name
        roots[name] = (f"{path}[{json.dumps(name)}]", None)
        if value.identifier == "COPY_LOCATION":
            roots["Constraint"] = (roots[name][0], name)
        if value.identifier == "ARMATURE":
            constraint.targets.new()
            roots["ConstraintTargetBone"] = (roots[name][0] + ".targets[0]", None)
    action = D.actions.new("ParityAction")
    ob.animation_data_create().action = action
    fcurve = action.fcurve_ensure_for_datablock(ob, "location", index=0)
    fcurve.keyframe_points.insert(1, 0)
    tree = D.node_groups.new("ParityTree", "ShaderNodeTree")
    tree.use_fake_user = True
    rgb = tree.nodes.new("ShaderNodeRGB")
    emission = tree.nodes.new("ShaderNodeEmission")
    tree.links.new(rgb.outputs[0], emission.inputs[0])
    D.texts.new("ParityText").from_string("Baku RNA parity\n")
    C.view_layer.objects.active = ob
    sys.dont_write_bytecode = True
    from bpy_parity_render import fixture as render_fixture
    render_fixture(bpy, roots)
    C.view_layer.update()
    return roots


def stock_inventory(bpy, roots):
    result = {}
    for type_name, (path, base) in roots.items():
        obj = eval(path, {"__builtins__": {}}, {"D": bpy.data, "C": bpy.context})
        rna = getattr(bpy.types, type_name).bl_rna
        candidates = {p.identifier: ("property", p.type, p.is_readonly) for p in rna.properties}
        candidates.update({f.identifier: ("method", None, True) for f in rna.functions})
        if not base:
            for name in dir(obj):
                if not name.startswith("_") and name not in candidates:
                    candidates[name] = (None, None, None)
        rows = {}
        for name, (kind, shape, readonly) in sorted(candidates.items()):
            try:
                val = getattr(obj, name)
            except (AttributeError, RuntimeError, TypeError, ValueError):
                # Dynamic context and subclass-specific property not valid on this sample.
                continue
            rows[name] = {"kind": kind or ("method" if callable(val) else "property"),
                          "rna_type": shape, "readonly": readonly,
                          "ui_only": (
                              name in UI_ONLY.get(type_name, set())
                              or name.startswith(("draw", "gl_"))
                              and (kind == "method" or type_name in {"Node", "NodeSocket"})
                              or name.endswith("_lazy_function_graph")
                              or name in {"annotation", "unit_test_compare", "update_gpu_tag"}
                          ),
                          "stock_null": val is None}
        result[type_name] = {"path": path, "members": rows}
    return result


def probe(blend, inventory, types):
    paths = {name: inventory[name]["path"] for name in types}
    members = {name: {key: info["kind"] for key, info in inventory[name]["members"].items()} for name in types}
    samples = ",\n".join(f"  {json.dumps(name)}: () => ({path})" for name, path in paths.items())
    # ID subscripting reads custom data, not getattr(). Emit named accesses for RNA.
    identifiers = sorted({key for sample in members.values() for key in sample})
    accessors = ",\n".join(
        f"  {json.dumps(name)}: obj => obj.{name}" for name in identifiers if name.isidentifier()
    )
    return f"""await ba.session.open({{path: {json.dumps(str(blend))}}});
const members = {json.dumps(members)};
const samples = {{
{samples}
}};
const accessors = {{
{accessors}
}};
const result = {{}};
for (const type of Object.keys(samples)) {{
  try {{
    const obj = samples[type]();
    if (obj == null) {{ result[type] = {{sample: \"lookup returned no record\"}}; continue; }}
    const missing = {{}};
    for (const name of Object.keys(members[type])) {{
      try {{
        const value = Object.hasOwn(accessors, name) ? accessors[name](obj) : obj[name];
        if (value === undefined) missing[name] = \"host returned undefined\";
        else if (members[type][name] === \"method\" && typeof value !== \"function\") missing[name] = \"host did not return a function\";
      }} catch (error) {{ missing[name] = String(error.message); }}
    }}
    result[type] = {{missing}};
  }} catch (error) {{ result[type] = {{sample: String(error.message)}}; }}
}}
return result;
"""


def compare(inventory, observed):
    remaining = {}
    for type_name, sample in sorted(observed.items()):
        rows = inventory[type_name]["members"]
        if "sample" in sample:
            missing = dict.fromkeys(rows, sample["sample"])
        else:
            missing = sample["missing"]
        decisions = {}
        for name, failure in missing.items():
            prop = rows[name]
            if prop["ui_only"]:
                reason = "UI context or drawing; excluded from headless scope"
            elif name in DEBUG_ONLY:
                reason = "Debug or GPU drawing cache; excluded by the parity brief"
            elif "sample" in sample:
                reason = "sample unavailable; member was not inspected"
            else:
                reason = "headless parity gap; no verified binding for this sample"
            decisions[name] = {"reason": reason, "observation": failure, **prop}
        remaining[type_name] = decisions
    return remaining


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--workdir", required=True, type=pathlib.Path)
    p.add_argument("--ba", help="Baku executable plus isolated session options")
    p.add_argument("--baku-result", type=pathlib.Path, help="JSON from an existing probe run")
    p.add_argument("--type", action="append", help="limit the Baku probe to these types")
    p.add_argument("--existing-fixture", action="store_true", help="reuse the saved stock inventory and .blend")
    args = p.parse_args(sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else sys.argv[1:])
    workdir = args.workdir.resolve()
    workdir.mkdir(parents=True, exist_ok=True)
    blend = workdir / "bpy-parity.blend"
    stock = workdir / "bpy-stock.json"
    if args.baku_result or args.existing_fixture:
        inventory = json.loads(stock.read_text())
    else:
        import bpy
        inventory = stock_inventory(bpy, fixture(bpy))
        bpy.ops.wm.save_as_mainfile(filepath=str(blend))
        stock.write_text(json.dumps(inventory, indent=2) + "\n")
    if args.baku_result:
        response = json.loads(args.baku_result.read_text())
    else:
        script = workdir / "bpy-parity.js"
        selected = args.type or inventory
        if unknown := set(selected) - inventory.keys():
            p.error("unknown fixture types: " + ", ".join(sorted(unknown)))
        script.write_text(probe(blend, inventory, selected))
        if not args.ba:
            return
        cli = shlex.split(args.ba)
        proc = subprocess.run([*cli, "script", str(script), "--root", str(workdir)], check=True, text=True, stdout=subprocess.PIPE)
        response = json.loads(proc.stdout)
    if response.get("truncated"):
        raise RuntimeError("probe result was truncated; split it with --type")
    observed = response.get("result", response)
    if observed is None and response.get("result_file"):
        observed = json.loads(pathlib.Path(response["result_file"]).read_text())
    if not isinstance(observed, dict):
        raise ValueError("expected an inventory object or a script result containing one")
    report = compare(inventory, observed)
    (workdir / "bpy-missing.json").write_text(json.dumps(report, indent=2) + "\n")
    for name, entries in report.items():
        print(f"{name}: {len(entries)} missing ({sum(row['ui_only'] for row in entries.values())} UI-only)")


if __name__ == "__main__":
    main()
