import bpy, json, math, os, sys

bpy.ops.wm.read_factory_settings(use_empty=True)
sc = bpy.context.scene
sc.frame_start = 1
sc.frame_end = 10
sc.render.fps = 24
sc.render.fps_base = 1.0
sc.frame_set(1)

def make_obj(name, verts=None, edges=None, faces=None):
    m = bpy.data.meshes.new(name + "_M")
    if verts is None:
        verts = [(0.0, 0.0, 0.0)]
    m.from_pydata(verts, edges or [], faces or [])
    m.update()
    o = bpy.data.objects.new(name, m)
    sc.collection.objects.link(o)
    mod = o.modifiers.new("GN", 'NODES')
    ng = bpy.data.node_groups.new(name + "_NG", "GeometryNodeTree")
    ng.interface.new_socket("Geometry", in_out='INPUT', socket_type='NodeSocketGeometry')
    ng.interface.new_socket("Geometry", in_out='OUTPUT', socket_type='NodeSocketGeometry')
    mod.node_group = ng
    gi = ng.nodes.new("NodeGroupInput")
    go = ng.nodes.new("NodeGroupOutput")
    return o, ng, gi, go

def L(ng, a, b):
    return ng.links.new(a, b)

# 1. repeat_all_types
o, ng, gi, go = make_obj("repeat_all_types", [(0,0,0), (1,0,0), (0,1,0)], [], [(0,1,2)])
ri = ng.nodes.new("GeometryNodeRepeatInput")
ro = ng.nodes.new("GeometryNodeRepeatOutput")
ri.pair_with_output(ro)
ro.repeat_items.new('FLOAT', 'F')
ro.repeat_items.new('INT', 'I')
ro.repeat_items.new('VECTOR', 'V')
ro.repeat_items.new('BOOLEAN', 'B')
ro.repeat_items.new('RGBA', 'C')
ro.repeat_items.new('ROTATION', 'R')
ro.repeat_items.new('MATRIX', 'M')
ri.inputs["Iterations"].default_value = 5
ri.inputs["F"].default_value = 1.0
ri.inputs["I"].default_value = 2
ri.inputs["V"].default_value = (0.5, 0.0, 0.0)
ri.inputs["B"].default_value = False
ri.inputs["C"].default_value = (0.1, 0.2, 0.3, 1.0)
L(ng, gi.outputs[0], ri.inputs["Geometry"])
sp = ng.nodes.new("GeometryNodeSetPosition")
L(ng, ri.outputs["Geometry"], sp.inputs["Geometry"])
L(ng, ri.outputs["V"], sp.inputs["Offset"])
L(ng, sp.outputs["Geometry"], ro.inputs["Geometry"])
add_f = ng.nodes.new("ShaderNodeMath"); add_f.operation = 'ADD'
add_f.inputs[1].default_value = 0.5
L(ng, ri.outputs["F"], add_f.inputs[0]); L(ng, add_f.outputs[0], ro.inputs["F"])
add_i = ng.nodes.new("ShaderNodeMath"); add_i.operation = 'ADD'
L(ng, ri.outputs["I"], add_i.inputs[0]); L(ng, ri.outputs["Iteration"], add_i.inputs[1])
L(ng, add_i.outputs[0], ro.inputs["I"])
add_v = ng.nodes.new("ShaderNodeVectorMath"); add_v.operation = 'ADD'
add_v.inputs[1].default_value = (0.0, 0.25, 0.0)
L(ng, ri.outputs["V"], add_v.inputs[0]); L(ng, add_v.outputs[0], ro.inputs["V"])
not_b = ng.nodes.new("FunctionNodeBooleanMath"); not_b.operation = 'NOT'
L(ng, ri.outputs["B"], not_b.inputs[0]); L(ng, not_b.outputs[0], ro.inputs["B"])
mix_c = ng.nodes.new("ShaderNodeMix"); mix_c.data_type = 'RGBA'; mix_c.blend_type = 'ADD'
mix_c.inputs["Factor"].default_value = 1.0
mix_c.inputs[7].default_value = (0.1, 0.0, 0.0, 0.0)
L(ng, ri.outputs["C"], mix_c.inputs[6]); L(ng, mix_c.outputs[2], ro.inputs["C"])
rr = ng.nodes.new("FunctionNodeRotateRotation")
rr.inputs["Rotate By"].default_value = (0.0, 0.0, math.pi / 10.0)
L(ng, ri.outputs["R"], rr.inputs["Rotation"]); L(ng, rr.outputs[0], ro.inputs["R"])
ct = ng.nodes.new("FunctionNodeCombineTransform")
ct.inputs["Translation"].default_value = (0.0, 0.0, 1.0)
mm = ng.nodes.new("FunctionNodeMatrixMultiply")
L(ng, ri.outputs["M"], mm.inputs[0]); L(ng, ct.outputs[0], mm.inputs[1]); L(ng, mm.outputs[0], ro.inputs["M"])
# Store F, I, B, C and apply final M translation via Transform
tr = ng.nodes.new("GeometryNodeTransform")
tr.inputs["Mode"].default_value = 'Matrix'
L(ng, ro.outputs["Geometry"], tr.inputs["Geometry"])
L(ng, ro.outputs["M"], tr.inputs["Transform"])
sf = ng.nodes.new("GeometryNodeStoreNamedAttribute"); sf.data_type = 'FLOAT'; sf.inputs["Name"].default_value = "out_f"
L(ng, tr.outputs[0], sf.inputs["Geometry"]); L(ng, ro.outputs["F"], sf.inputs["Value"])
si_n = ng.nodes.new("GeometryNodeStoreNamedAttribute"); si_n.data_type = 'INT'; si_n.inputs["Name"].default_value = "out_i"
L(ng, sf.outputs[0], si_n.inputs["Geometry"]); L(ng, ro.outputs["I"], si_n.inputs["Value"])
sb = ng.nodes.new("GeometryNodeStoreNamedAttribute"); sb.data_type = 'BOOLEAN'; sb.inputs["Name"].default_value = "out_b"
L(ng, si_n.outputs[0], sb.inputs["Geometry"]); L(ng, ro.outputs["B"], sb.inputs["Value"])
sc_n = ng.nodes.new("GeometryNodeStoreNamedAttribute"); sc_n.data_type = 'FLOAT_COLOR'; sc_n.inputs["Name"].default_value = "out_c"
L(ng, sb.outputs[0], sc_n.inputs["Geometry"]); L(ng, ro.outputs["C"], sc_n.inputs["Value"])
L(ng, sc_n.outputs[0], go.inputs[0])

# 2. repeat_nested (3 x 4 = 12)
o, ng, gi, go = make_obj("repeat_nested", [(0,0,0)])
ri1 = ng.nodes.new("GeometryNodeRepeatInput"); ro1 = ng.nodes.new("GeometryNodeRepeatOutput"); ri1.pair_with_output(ro1)
ri2 = ng.nodes.new("GeometryNodeRepeatInput"); ro2 = ng.nodes.new("GeometryNodeRepeatOutput"); ri2.pair_with_output(ro2)
ri1.inputs["Iterations"].default_value = 3
ri2.inputs["Iterations"].default_value = 4
sp = ng.nodes.new("GeometryNodeSetPosition"); sp.inputs["Offset"].default_value = (1.0, 0.0, 0.0)
L(ng, gi.outputs[0], ri1.inputs["Geometry"])
L(ng, ri1.outputs["Geometry"], ri2.inputs["Geometry"])
L(ng, ri2.outputs["Geometry"], sp.inputs["Geometry"])
L(ng, sp.outputs["Geometry"], ro2.inputs["Geometry"])
L(ng, ro2.outputs["Geometry"], ro1.inputs["Geometry"])
L(ng, ro1.outputs["Geometry"], go.inputs[0])

# 3. repeat_zero
o, ng, gi, go = make_obj("repeat_zero", [(2,3,4)])
ri = ng.nodes.new("GeometryNodeRepeatInput"); ro = ng.nodes.new("GeometryNodeRepeatOutput"); ri.pair_with_output(ro)
ri.inputs["Iterations"].default_value = 0
sp = ng.nodes.new("GeometryNodeSetPosition"); sp.inputs["Offset"].default_value = (99.0, 0.0, 0.0)
L(ng, gi.outputs[0], ri.inputs["Geometry"]); L(ng, ri.outputs["Geometry"], sp.inputs["Geometry"])
L(ng, sp.outputs["Geometry"], ro.inputs["Geometry"]); L(ng, ro.outputs["Geometry"], go.inputs[0])

# 4. foreach_point
o, ng, gi, go = make_obj("foreach_point", [(0,0,0), (3,0,0), (6,0,0)])
fi = ng.nodes.new("GeometryNodeForeachGeometryElementInput")
fo = ng.nodes.new("GeometryNodeForeachGeometryElementOutput")
fi.pair_with_output(fo); fo.domain = 'POINT'
fo.input_items.new('VECTOR', 'Pos')
pos = ng.nodes.new("GeometryNodeInputPosition")
L(ng, gi.outputs[0], fi.inputs["Geometry"]); L(ng, pos.outputs[0], fi.inputs["Pos"])
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (1,1,1)
tr = ng.nodes.new("GeometryNodeTransform")
L(ng, cb.outputs["Mesh"], tr.inputs["Geometry"]); L(ng, fi.outputs["Pos"], tr.inputs["Translation"])
L(ng, tr.outputs[0], fo.inputs["Geometry"])
gen_out = [s for s in fo.outputs if s.identifier.startswith("Generation_")][0]
L(ng, gen_out, go.inputs[0])

# 5. foreach_edge
o, ng, gi, go = make_obj("foreach_edge")
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (2,2,2)
fi = ng.nodes.new("GeometryNodeForeachGeometryElementInput")
fo = ng.nodes.new("GeometryNodeForeachGeometryElementOutput")
fi.pair_with_output(fo); fo.domain = 'EDGE'
L(ng, cb.outputs["Mesh"], fi.inputs["Geometry"])
sp = ng.nodes.new("GeometryNodeSetPosition")
comb = ng.nodes.new("ShaderNodeCombineXYZ")
L(ng, fi.outputs["Index"], comb.inputs["Z"])
L(ng, fi.outputs["Element"], sp.inputs["Geometry"]); L(ng, comb.outputs[0], sp.inputs["Offset"])
L(ng, sp.outputs[0], fo.inputs["Geometry"])
L(ng, [s for s in fo.outputs if s.identifier.startswith("Generation_")][0], go.inputs[0])

# 6. foreach_face
o, ng, gi, go = make_obj("foreach_face")
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (2,2,2)
fi = ng.nodes.new("GeometryNodeForeachGeometryElementInput")
fo = ng.nodes.new("GeometryNodeForeachGeometryElementOutput")
fi.pair_with_output(fo); fo.domain = 'FACE'
L(ng, cb.outputs["Mesh"], fi.inputs["Geometry"])
sp = ng.nodes.new("GeometryNodeSetPosition")
comb = ng.nodes.new("ShaderNodeCombineXYZ")
L(ng, fi.outputs["Index"], comb.inputs["X"])
L(ng, fi.outputs["Element"], sp.inputs["Geometry"]); L(ng, comb.outputs[0], sp.inputs["Offset"])
L(ng, sp.outputs[0], fo.inputs["Geometry"])
L(ng, [s for s in fo.outputs if s.identifier.startswith("Generation_")][0], go.inputs[0])

# 7. foreach_spline
o, ng, gi, go = make_obj("foreach_spline")
l1 = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); l1.inputs["End"].default_value = (0,0,1)
l2 = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); l2.inputs["Start"].default_value = (2,0,0); l2.inputs["End"].default_value = (2,0,1)
jg = ng.nodes.new("GeometryNodeJoinGeometry"); L(ng, l1.outputs[0], jg.inputs[0]); L(ng, l2.outputs[0], jg.inputs[0])
fi = ng.nodes.new("GeometryNodeForeachGeometryElementInput")
fo = ng.nodes.new("GeometryNodeForeachGeometryElementOutput")
fi.pair_with_output(fo); fo.domain = 'CURVE'
L(ng, jg.outputs[0], fi.inputs["Geometry"])
sp = ng.nodes.new("GeometryNodeSetPosition")
comb = ng.nodes.new("ShaderNodeCombineXYZ"); L(ng, fi.outputs["Index"], comb.inputs["Y"])
L(ng, fi.outputs["Element"], sp.inputs["Geometry"]); L(ng, comb.outputs[0], sp.inputs["Offset"])
L(ng, sp.outputs[0], fo.inputs["Geometry"])
c2m = ng.nodes.new("GeometryNodeCurveToMesh")
L(ng, [s for s in fo.outputs if s.identifier.startswith("Generation_")][0], c2m.inputs["Curve"])
L(ng, c2m.outputs[0], go.inputs[0])

# 8. foreach_instance
o, ng, gi, go = make_obj("foreach_instance")
ml = ng.nodes.new("GeometryNodeMeshLine"); ml.inputs["Count"].default_value = 3; ml.inputs["Offset"].default_value = (2,0,0)
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (1,1,1)
iop = ng.nodes.new("GeometryNodeInstanceOnPoints")
L(ng, ml.outputs[0], iop.inputs["Points"]); L(ng, cb.outputs["Mesh"], iop.inputs["Instance"])
fi = ng.nodes.new("GeometryNodeForeachGeometryElementInput")
fo = ng.nodes.new("GeometryNodeForeachGeometryElementOutput")
fi.pair_with_output(fo); fo.domain = 'INSTANCE'
L(ng, iop.outputs[0], fi.inputs["Geometry"])
ti = ng.nodes.new("GeometryNodeTranslateInstances")
comb = ng.nodes.new("ShaderNodeCombineXYZ"); L(ng, fi.outputs["Index"], comb.inputs["Z"])
L(ng, fi.outputs["Element"], ti.inputs["Instances"]); L(ng, comb.outputs[0], ti.inputs["Translation"])
L(ng, ti.outputs[0], fo.inputs["Geometry"])
ri_n = ng.nodes.new("GeometryNodeRealizeInstances")
L(ng, [s for s in fo.outputs if s.identifier.startswith("Generation_")][0], ri_n.inputs["Geometry"])
L(ng, ri_n.outputs[0], go.inputs[0])

# 9. sim_step
o, ng, gi, go = make_obj("sim_step", [(0,0,0)])
si = ng.nodes.new("GeometryNodeSimulationInput"); so = ng.nodes.new("GeometryNodeSimulationOutput"); si.pair_with_output(so)
so.state_items.new('FLOAT', 'Vel')
si.inputs["Vel"].default_value = 1.0
L(ng, gi.outputs[0], si.inputs["Geometry"])
sp = ng.nodes.new("GeometryNodeSetPosition")
comb = ng.nodes.new("ShaderNodeCombineXYZ")
L(ng, si.outputs["Delta Time"], comb.inputs["X"])
L(ng, si.outputs["Vel"], comb.inputs["Y"])
L(ng, si.outputs["Geometry"], sp.inputs["Geometry"]); L(ng, comb.outputs[0], sp.inputs["Offset"])
add = ng.nodes.new("ShaderNodeMath"); add.operation = 'ADD'; add.inputs[1].default_value = 2.0
L(ng, si.outputs["Vel"], add.inputs[0]); L(ng, add.outputs[0], so.inputs["Vel"])
L(ng, sp.outputs[0], so.inputs["Geometry"]); L(ng, so.outputs["Geometry"], go.inputs[0])

# 10. curve_line_to_mesh_caps
o, ng, gi, go = make_obj("curve_line_to_mesh_caps")
cl = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); cl.inputs["Start"].default_value = (0,0,0); cl.inputs["End"].default_value = (0,0,2)
rc = ng.nodes.new("GeometryNodeResampleCurve"); rc.inputs["Mode"].default_value = 'Count'; rc.inputs["Count"].default_value = 5
sr = ng.nodes.new("GeometryNodeSetCurveRadius"); sr.inputs["Radius"].default_value = 0.5
ir = ng.nodes.new("GeometryNodeInputRadius")
cc = ng.nodes.new("GeometryNodeCurvePrimitiveCircle"); cc.inputs["Resolution"].default_value = 8; cc.inputs["Radius"].default_value = 1.0
c2m = ng.nodes.new("GeometryNodeCurveToMesh"); c2m.inputs["Fill Caps"].default_value = True
L(ng, cl.outputs[0], rc.inputs["Curve"]); L(ng, rc.outputs[0], sr.inputs["Curve"])
L(ng, sr.outputs[0], c2m.inputs["Curve"]); L(ng, cc.outputs["Curve"], c2m.inputs["Profile Curve"])
L(ng, ir.outputs[0], c2m.inputs["Scale"]); L(ng, c2m.outputs[0], go.inputs[0])

# 11. curve_resample_length
o, ng, gi, go = make_obj("curve_resample_length")
cl = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); cl.inputs["End"].default_value = (4,0,0)
rc = ng.nodes.new("GeometryNodeResampleCurve"); rc.inputs["Mode"].default_value = 'Length'; rc.inputs["Length"].default_value = 1.0
c2m = ng.nodes.new("GeometryNodeCurveToMesh")
L(ng, cl.outputs[0], rc.inputs["Curve"]); L(ng, rc.outputs[0], c2m.inputs["Curve"]); L(ng, c2m.outputs[0], go.inputs[0])

# 12. curve_bezier_eval
o, ng, gi, go = make_obj("curve_bezier_eval")
bz = ng.nodes.new("GeometryNodeCurvePrimitiveBezierSegment"); bz.inputs["Resolution"].default_value = 8
bz.inputs["Start"].default_value = (-1,0,0); bz.inputs["Start Handle"].default_value = (-0.5,1,0)
bz.inputs["End Handle"].default_value = (0.5,1,0); bz.inputs["End"].default_value = (1,0,0)
rc = ng.nodes.new("GeometryNodeResampleCurve"); rc.inputs["Mode"].default_value = 'Evaluated'
c2m = ng.nodes.new("GeometryNodeCurveToMesh")
L(ng, bz.outputs[0], rc.inputs["Curve"]); L(ng, rc.outputs[0], c2m.inputs["Curve"]); L(ng, c2m.outputs[0], go.inputs[0])

# 13. curve_quad_bezier_trim
o, ng, gi, go = make_obj("curve_quad_bezier_trim")
qb = ng.nodes.new("GeometryNodeCurveQuadraticBezier"); qb.inputs["Resolution"].default_value = 8
qb.inputs["Start"].default_value = (0,0,0); qb.inputs["Middle"].default_value = (1,2,0); qb.inputs["End"].default_value = (2,0,0)
tm = ng.nodes.new("GeometryNodeTrimCurve"); tm.mode = 'FACTOR'
tm.inputs["Start"].default_value = 0.25; tm.inputs["End"].default_value = 0.75
c2m = ng.nodes.new("GeometryNodeCurveToMesh")
L(ng, qb.outputs[0], tm.inputs["Curve"]); L(ng, tm.outputs[0], c2m.inputs["Curve"]); L(ng, c2m.outputs[0], go.inputs[0])

# 14. curve_params_endpoint
o, ng, gi, go = make_obj("curve_params_endpoint")
cl = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); cl.inputs["End"].default_value = (0,0,4)
rc = ng.nodes.new("GeometryNodeResampleCurve"); rc.inputs["Count"].default_value = 5
ep = ng.nodes.new("GeometryNodeCurveEndpointSelection"); ep.inputs["Start Size"].default_value = 1; ep.inputs["End Size"].default_value = 1
sp_p = ng.nodes.new("GeometryNodeSplineParameter")
comb = ng.nodes.new("ShaderNodeCombineXYZ"); L(ng, sp_p.outputs["Factor"], comb.inputs["X"])
sp = ng.nodes.new("GeometryNodeSetPosition")
L(ng, cl.outputs[0], rc.inputs["Curve"]); L(ng, rc.outputs[0], sp.inputs["Geometry"])
L(ng, ep.outputs[0], sp.inputs["Selection"]); L(ng, comb.outputs[0], sp.inputs["Offset"])
c2m = ng.nodes.new("GeometryNodeCurveToMesh")
L(ng, sp.outputs[0], c2m.inputs["Curve"]); L(ng, c2m.outputs[0], go.inputs[0])

# 15. mesh_to_curve_roundtrip
o, ng, gi, go = make_obj("mesh_to_curve_roundtrip")
mc = ng.nodes.new("GeometryNodeMeshCircle"); mc.inputs["Vertices"].default_value = 6; mc.inputs["Radius"].default_value = 1.0
m2c = ng.nodes.new("GeometryNodeMeshToCurve")
cc = ng.nodes.new("GeometryNodeCurvePrimitiveCircle"); cc.inputs["Resolution"].default_value = 4; cc.inputs["Radius"].default_value = 0.1
c2m = ng.nodes.new("GeometryNodeCurveToMesh")
L(ng, mc.outputs[0], m2c.inputs["Mesh"]); L(ng, m2c.outputs[0], c2m.inputs["Curve"])
L(ng, cc.outputs["Curve"], c2m.inputs["Profile Curve"]); L(ng, c2m.outputs[0], go.inputs[0])

# 16. curve_interpolate_hair
o, ng, gi, go = make_obj("curve_interpolate_hair")
g1 = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); g1.inputs["Start"].default_value = (0,0,0); g1.inputs["End"].default_value = (0,0,2)
g2 = ng.nodes.new("GeometryNodeCurvePrimitiveLine"); g2.inputs["Start"].default_value = (2,0,0); g2.inputs["End"].default_value = (2,1,2)
jg = ng.nodes.new("GeometryNodeJoinGeometry"); L(ng, g1.outputs[0], jg.inputs[0]); L(ng, g2.outputs[0], jg.inputs[0])
pts = ng.nodes.new("GeometryNodePoints"); pts.inputs["Count"].default_value = 3
idx = ng.nodes.new("GeometryNodeInputIndex")
comb = ng.nodes.new("ShaderNodeCombineXYZ"); L(ng, idx.outputs[0], comb.inputs["X"]); L(ng, comb.outputs[0], pts.inputs["Position"])
ic = ng.nodes.new("GeometryNodeInterpolateCurves"); ic.inputs["Max Neighbors"].default_value = 2
L(ng, jg.outputs[0], ic.inputs["Guide Curves"]); L(ng, pts.outputs[0], ic.inputs["Points"])
c2m = ng.nodes.new("GeometryNodeCurveToMesh"); L(ng, ic.outputs["Curves"], c2m.inputs["Curve"]); L(ng, c2m.outputs[0], go.inputs[0])

# 17. vol_mesh_to_vol_to_mesh
o, ng, gi, go = make_obj("vol_mesh_to_vol_to_mesh")
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (2,2,2)
m2v = ng.nodes.new("GeometryNodeMeshToVolume"); m2v.inputs["Resolution Mode"].default_value = 'Size'
m2v.inputs["Voxel Size"].default_value = 0.25; m2v.inputs["Density"].default_value = 1.0; m2v.inputs["Interior Band Width"].default_value = 0.5
v2m = ng.nodes.new("GeometryNodeVolumeToMesh"); v2m.inputs["Threshold"].default_value = 0.5
L(ng, cb.outputs["Mesh"], m2v.inputs["Mesh"]); L(ng, m2v.outputs[0], v2m.inputs["Volume"]); L(ng, v2m.outputs[0], go.inputs[0])

# 18. vol_points_to_vol_to_mesh
o, ng, gi, go = make_obj("vol_points_to_vol_to_mesh")
pts = ng.nodes.new("GeometryNodePoints"); pts.inputs["Count"].default_value = 1
p2v = ng.nodes.new("GeometryNodePointsToVolume"); p2v.inputs["Resolution Mode"].default_value = 'Size'
p2v.inputs["Voxel Size"].default_value = 0.2; p2v.inputs["Radius"].default_value = 1.0; p2v.inputs["Density"].default_value = 1.0
v2m = ng.nodes.new("GeometryNodeVolumeToMesh"); v2m.inputs["Threshold"].default_value = 0.5
L(ng, pts.outputs[0], p2v.inputs["Points"]); L(ng, p2v.outputs[0], v2m.inputs["Volume"]); L(ng, v2m.outputs[0], go.inputs[0])

# 19. vol_cube_to_mesh
o, ng, gi, go = make_obj("vol_cube_to_mesh")
vc = ng.nodes.new("GeometryNodeVolumeCube")
vc.inputs["Min"].default_value = (-1,-1,-1); vc.inputs["Max"].default_value = (1,1,1)
vc.inputs["Resolution X"].default_value = 12; vc.inputs["Resolution Y"].default_value = 12; vc.inputs["Resolution Z"].default_value = 12
pos = ng.nodes.new("GeometryNodeInputPosition")
ln = ng.nodes.new("ShaderNodeVectorMath"); ln.operation = 'LENGTH'; L(ng, pos.outputs[0], ln.inputs[0])
sub = ng.nodes.new("ShaderNodeMath"); sub.operation = 'SUBTRACT'; sub.inputs[0].default_value = 1.0; L(ng, ln.outputs["Value"], sub.inputs[1])
L(ng, sub.outputs[0], vc.inputs["Density"])
v2m = ng.nodes.new("GeometryNodeVolumeToMesh"); v2m.inputs["Threshold"].default_value = 0.2
L(ng, vc.outputs[0], v2m.inputs["Volume"]); L(ng, v2m.outputs[0], go.inputs[0])

# 20. sdf_offset_union
o, ng, gi, go = make_obj("sdf_offset_union")
c1 = ng.nodes.new("GeometryNodeMeshCube"); c1.inputs["Size"].default_value = (2,2,2)
c2 = ng.nodes.new("GeometryNodeMeshCube"); c2.inputs["Size"].default_value = (2,2,2)
tr = ng.nodes.new("GeometryNodeTransform"); tr.inputs["Translation"].default_value = (1.5,0,0); L(ng, c2.outputs["Mesh"], tr.inputs["Geometry"])
s1 = ng.nodes.new("GeometryNodeMeshToSDFGrid"); s1.inputs["Voxel Size"].default_value = 0.2; s1.inputs["Band Width"].default_value = 5
s2 = ng.nodes.new("GeometryNodeMeshToSDFGrid"); s2.inputs["Voxel Size"].default_value = 0.2; s2.inputs["Band Width"].default_value = 5
L(ng, c1.outputs["Mesh"], s1.inputs["Mesh"]); L(ng, tr.outputs[0], s2.inputs["Mesh"])
off = ng.nodes.new("GeometryNodeSDFGridOffset"); off.inputs["Distance"].default_value = 0.4; L(ng, s1.outputs[0], off.inputs["Grid"])
sb = ng.nodes.new("GeometryNodeSDFGridBoolean"); sb.operation = 'UNION'
L(ng, off.outputs[0], sb.inputs["Grid 2"]); L(ng, s2.outputs[0], sb.inputs["Grid 2"])
sbg = ng.nodes.new("GeometryNodeSetGridBackground"); sbg.inputs["Background"].default_value = 1.0; L(ng, sb.outputs[0], sbg.inputs["Grid"])
g2m = ng.nodes.new("GeometryNodeGridToMesh"); g2m.inputs["Threshold"].default_value = 0.0
L(ng, sbg.outputs[0], g2m.inputs["Grid"]); L(ng, g2m.outputs[0], go.inputs[0])

# 21. mesh_split_edges
o, ng, gi, go = make_obj("mesh_split_edges")
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (2,2,2)
se = ng.nodes.new("GeometryNodeSplitEdges")
L(ng, cb.outputs["Mesh"], se.inputs["Mesh"]); L(ng, se.outputs[0], go.inputs[0])

# 22. mesh_dual
o, ng, gi, go = make_obj("mesh_dual")
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (2,2,2)
dm = ng.nodes.new("GeometryNodeDualMesh")
L(ng, cb.outputs["Mesh"], dm.inputs["Mesh"]); L(ng, dm.outputs[0], go.inputs[0])

# 23. mesh_scale_elements
o, ng, gi, go = make_obj("mesh_scale_elements")
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (2,2,2)
se = ng.nodes.new("GeometryNodeSplitEdges")
sce = ng.nodes.new("GeometryNodeScaleElements"); sce.domain = 'FACE'; sce.inputs["Scale"].default_value = 0.5
L(ng, cb.outputs["Mesh"], se.inputs["Mesh"]); L(ng, se.outputs[0], sce.inputs["Geometry"]); L(ng, sce.outputs[0], go.inputs[0])

# 24. mesh_boolean_diff
o, ng, gi, go = make_obj("mesh_boolean_diff")
c1 = ng.nodes.new("GeometryNodeMeshCube"); c1.inputs["Size"].default_value = (2,2,2)
c2 = ng.nodes.new("GeometryNodeMeshCube"); c2.inputs["Size"].default_value = (2,2,2)
tr = ng.nodes.new("GeometryNodeTransform"); tr.inputs["Translation"].default_value = (1,0,0); L(ng, c2.outputs["Mesh"], tr.inputs["Geometry"])
mb = ng.nodes.new("GeometryNodeMeshBoolean"); mb.operation = 'DIFFERENCE'; mb.solver = 'MANIFOLD'
L(ng, c1.outputs["Mesh"], mb.inputs["Mesh 1"]); L(ng, tr.outputs[0], mb.inputs["Mesh 2"]); L(ng, mb.outputs["Mesh"], go.inputs[0])

# 25. instances_trs
o, ng, gi, go = make_obj("instances_trs")
ml = ng.nodes.new("GeometryNodeMeshLine"); ml.inputs["Count"].default_value = 3; ml.inputs["Offset"].default_value = (2,0,0)
cb = ng.nodes.new("GeometryNodeMeshCube"); cb.inputs["Size"].default_value = (1,1,1)
iop = ng.nodes.new("GeometryNodeInstanceOnPoints"); L(ng, ml.outputs[0], iop.inputs["Points"]); L(ng, cb.outputs["Mesh"], iop.inputs["Instance"])
ti = ng.nodes.new("GeometryNodeTranslateInstances"); ti.inputs["Translation"].default_value = (0,1,0)
ri_t = ng.nodes.new("GeometryNodeRotateInstances"); ri_t.inputs["Rotation"].default_value = (0,0,math.pi/2)
si_t = ng.nodes.new("GeometryNodeScaleInstances"); si_t.inputs["Scale"].default_value = (1,2,1)
rl = ng.nodes.new("GeometryNodeRealizeInstances")
L(ng, iop.outputs[0], ti.inputs["Instances"]); L(ng, ti.outputs[0], ri_t.inputs["Instances"])
L(ng, ri_t.outputs[0], si_t.inputs["Instances"]); L(ng, si_t.outputs[0], rl.inputs["Geometry"]); L(ng, rl.outputs[0], go.inputs[0])

# 26. fields_raycast_accum_menu
o, ng, gi, go = make_obj("fields_raycast_accum_menu")
gr = ng.nodes.new("GeometryNodeMeshGrid"); gr.inputs["Size X"].default_value = 2.0; gr.inputs["Size Y"].default_value = 2.0
gr.inputs["Vertices X"].default_value = 3; gr.inputs["Vertices Y"].default_value = 3
tgt = ng.nodes.new("GeometryNodeMeshGrid"); tgt.inputs["Size X"].default_value = 10.0; tgt.inputs["Size Y"].default_value = 10.0
tr = ng.nodes.new("GeometryNodeTransform"); tr.inputs["Translation"].default_value = (0,0,5); L(ng, tgt.outputs["Mesh"], tr.inputs["Geometry"])
rc = ng.nodes.new("GeometryNodeRaycast"); rc.inputs["Ray Direction"].default_value = (0,0,1); rc.inputs["Ray Length"].default_value = 10.0
L(ng, tr.outputs[0], rc.inputs["Target Geometry"])
acc = ng.nodes.new("GeometryNodeAccumulateField"); acc.data_type = 'FLOAT'; acc.domain = 'POINT'; acc.inputs["Value"].default_value = 1.0
ca = ng.nodes.new("GeometryNodeCaptureAttribute"); ca.domain = 'POINT'; ca.capture_items.new('FLOAT', 'Dist')
L(ng, gr.outputs["Mesh"], ca.inputs["Geometry"]); L(ng, rc.outputs["Hit Distance"], ca.inputs["Dist"])
ms = ng.nodes.new("GeometryNodeMenuSwitch"); ms.data_type = 'FLOAT'
ms.inputs["Menu"].default_value = 'B'
ms.inputs[1].default_value = 0.0; ms.inputs[2].default_value = 2.0
sp = ng.nodes.new("GeometryNodeSetPosition")
comb = ng.nodes.new("ShaderNodeCombineXYZ")
L(ng, ca.outputs["Dist"], comb.inputs["Z"])
L(ng, ca.outputs["Geometry"], sp.inputs["Geometry"]); L(ng, comb.outputs[0], sp.inputs["Offset"])
s1 = ng.nodes.new("GeometryNodeStoreNamedAttribute"); s1.data_type = 'FLOAT'; s1.inputs["Name"].default_value = "acc_lead"
L(ng, sp.outputs[0], s1.inputs["Geometry"]); L(ng, acc.outputs["Leading"], s1.inputs["Value"])
s2 = ng.nodes.new("GeometryNodeStoreNamedAttribute"); s2.data_type = 'FLOAT'; s2.inputs["Name"].default_value = "menu_v"
L(ng, s1.outputs[0], s2.inputs["Geometry"]); L(ng, ms.outputs["Output"], s2.inputs["Value"])
L(ng, s2.outputs[0], go.inputs[0])

# 27. custom_normals_merge
o, ng, gi, go = make_obj("custom_normals_merge",
    [(0,0,0),(1,0,0),(1,1,0),(0,1,0), (1,0,0),(2,0,0),(2,1,0),(1,1,0)],
    [],
    [(0,1,2,3),(4,5,6,7)])
# Set custom split normals pointing (0, 0, 1) tilted to (0.6, 0, 0.8)
o.data.normals_split_custom_set([(0.6, 0.0, 0.8)] * 8)
o.data.update()
mbd = ng.nodes.new("GeometryNodeMergeByDistance"); mbd.inputs["Distance"].default_value = 0.001
nrm = ng.nodes.new("GeometryNodeInputNormal")
sp = ng.nodes.new("GeometryNodeSetPosition")
L(ng, gi.outputs[0], mbd.inputs["Geometry"]); L(ng, mbd.outputs[0], sp.inputs["Geometry"])
L(ng, nrm.outputs["Normal"], sp.inputs["Offset"]); L(ng, sp.outputs[0], go.inputs[0])

# 28. textures_ramp_curve
o, ng, gi, go = make_obj("textures_ramp_curve")
gr = ng.nodes.new("GeometryNodeMeshGrid"); gr.inputs["Vertices X"].default_value = 3; gr.inputs["Vertices Y"].default_value = 3
wv = ng.nodes.new("ShaderNodeTexWave"); wv.inputs["Scale"].default_value = 1.0
vr = ng.nodes.new("ShaderNodeTexVoronoi"); vr.inputs["Scale"].default_value = 2.0
cr = ng.nodes.new("ShaderNodeValToRGB")
cr.color_ramp.elements[0].color = (1,0,0,1); cr.color_ramp.elements[1].color = (0,0,1,1)
L(ng, wv.outputs["Fac"], cr.inputs["Fac"])
fc = ng.nodes.new("ShaderNodeFloatCurve")
fc.mapping.curves[0].points[0].location = (0.0, 0.2)
fc.mapping.curves[0].points[1].location = (1.0, 0.8)
fc.mapping.update()
L(ng, wv.outputs["Fac"], fc.inputs["Value"])
s1 = ng.nodes.new("GeometryNodeStoreNamedAttribute"); s1.data_type = 'FLOAT'; s1.inputs["Name"].default_value = "wave"
L(ng, gr.outputs["Mesh"], s1.inputs["Geometry"]); L(ng, wv.outputs["Fac"], s1.inputs["Value"])
s2 = ng.nodes.new("GeometryNodeStoreNamedAttribute"); s2.data_type = 'FLOAT'; s2.inputs["Name"].default_value = "fcurve"
L(ng, s1.outputs[0], s2.inputs["Geometry"]); L(ng, fc.outputs["Value"], s2.inputs["Value"])
s3 = ng.nodes.new("GeometryNodeStoreNamedAttribute"); s3.data_type = 'FLOAT_COLOR'; s3.inputs["Name"].default_value = "ramp"
L(ng, s2.outputs[0], s3.inputs["Geometry"]); L(ng, cr.outputs["Color"], s3.inputs["Value"])
s4 = ng.nodes.new("GeometryNodeStoreNamedAttribute"); s4.data_type = 'FLOAT'; s4.inputs["Name"].default_value = "vor"
L(ng, s3.outputs[0], s4.inputs["Geometry"]); L(ng, vr.outputs["Distance"], s4.inputs["Value"])
L(ng, s4.outputs[0], go.inputs[0])

# The bulk oracle is separate from the older named regression fixture. Run
# blender -b -t 2 --python generate_gn_parity.py -- --bulk gn_bulk.blend gn_bulk.json
# with Blender 5.3.1. A case's object and modifier tree share its short ID.
class Case:
    def __init__(self, name, source="mesh", voxel=None, baseline=None):
        self.name = name
        self.obj, self.tree, gi, self.output = make_obj(
            name, [(0, 0, 0), (2, 0, 0), (0, 1, 0), (0, 0, 2), (4, 0, 0)],
            [(3, 4)], [(0, 1, 2), (1, 0, 3)])
        self.voxel, self.baseline = voxel, baseline
        self.geometry = gi.outputs[0]
        self.index = self.node("GeometryNodeInputIndex").outputs[0]
        self.pos = self.node("GeometryNodeInputPosition").outputs[0]
        self.selection = self.compare("NOT_EQUAL", self.index, 1)
        if source in {"curve", "bezier", "catmull", "nurbs"}:
            self.geometry = self.curves(source)
        elif source == "points":
            self.geometry = self.points()
        elif source == "instances":
            self.geometry = self.node("GeometryNodeInstanceOnPoints",
                                      {"Points": self.geometry, "Instance": self.cube()}).outputs[0]

    @staticmethod
    def socket(sockets, key):
        if isinstance(key, int):
            return sockets[key]
        exact = next((s for s in sockets if s.identifier == key and s.enabled), None)
        return exact if exact is not None else next(s for s in sockets if s.name == key and s.enabled)

    def node(self, kind, inputs=None, **settings):
        node = self.tree.nodes.new(kind)
        for key, value in settings.items():
            setattr(node, key, value)
        for key, value in (inputs or {}).items():
            socket = self.socket(node.inputs, key)
            if isinstance(value, bpy.types.NodeSocket):
                L(self.tree, value, socket)
            else:
                socket.default_value = value
        return node

    def compare(self, operation, a, b):
        return self.node("FunctionNodeCompare", {"A": a, "B": b},
                         data_type="INT", operation=operation).outputs[0]

    def math(self, operation, a, b):
        return self.node("ShaderNodeMath", {0: a, 1: b}, operation=operation).outputs[0]

    def vec(self, x, y, z):
        return self.node("ShaderNodeCombineXYZ", {"X": x, "Y": y, "Z": z}).outputs[0]

    def cube(self, size=(2, 2, 2)):
        return self.node("GeometryNodeMeshCube", {"Size": size}).outputs[0]

    def join(self, *geometries):
        node = self.node("GeometryNodeJoinGeometry")
        for geo in reversed(geometries):
            L(self.tree, geo, node.inputs[0])
        return node.outputs[0]

    def curves(self, kind):
        controls = (((0, 0, 0), (1, 2, 0), (3, 0, 0)),
                    ((4, 0, 0), (6, 1, 1), (7, 0, 0)),
                    ((8, 0, 0), (9, 1, 0), (9, 2, 1)))
        curves = []
        for a, mid, b in controls:
            if kind == "bezier":
                n = self.node("GeometryNodeCurvePrimitiveBezierSegment", {
                    "Resolution": 4, "Start": a, "Start Handle": mid,
                    "End": b, "End Handle": (b[0] - 0.5, 1.0, 0.5)})
            else:
                n = self.node("GeometryNodeCurveQuadraticBezier", {
                    "Resolution": 4, "Start": a, "Middle": mid, "End": b})
            curves.append(n.outputs[0])
        result = self.join(*curves)
        if kind in {"catmull", "nurbs"}:
            result = self.node("GeometryNodeCurveSplineType", {"Curve": result},
                               spline_type={"catmull": "CATMULL_ROM", "nurbs": "NURBS"}[kind]).outputs[0]
        return result

    def points(self):
        return self.node("GeometryNodePoints", {"Count": 4, "Position": self.vec(self.index, 0.25, 0),
                                               "Radius": self.math("MULTIPLY_ADD", self.index, 0.1)}).outputs[0]

    def matrix(self, i):
        return self.node("FunctionNodeCombineTransform", {
            "Translation": (i, i + 2, -i), "Rotation": (0.15 * i, -0.25, 0.4),
            "Scale": (1 + 0.25 * i, 1, 0.75)}).outputs[0]

    def store(self, name, value, domain="POINT", kind=None):
        # Use independent consumers to observe the full rotation/matrix
        # instead of requiring Store Named Attribute to support every type.
        if kind is None and value.type == "ROTATION":
            value = self.node("FunctionNodeRotationToEuler", {"Rotation": value}).outputs[0]
        if kind is None and value.type == "MATRIX":
            for i, basis in enumerate(((1,0,0), (0,1,0), (0,0,1))):
                v = self.node("FunctionNodeTransformDirection", {"Transform": value, "Direction": basis})
                self.store(f"{name}_axis_{i}", v.outputs[0], domain)
            v = self.node("FunctionNodeTransformPoint", {"Transform": value, "Vector": (0,0,0)})
            self.store(f"{name}_translation", v.outputs[0], domain)
            return
        kind = kind or {"VALUE": "FLOAT", "INT": "INT", "BOOLEAN": "BOOLEAN",
                        "VECTOR": "FLOAT_VECTOR", "RGBA": "FLOAT_COLOR"}[value.type]
        self.geometry = self.node("GeometryNodeStoreNamedAttribute", {
            "Geometry": self.geometry, "Name": name, "Value": value},
            data_type=kind, domain=domain).outputs[0]

    def fields(self, node, domain="POINT"):
        for s in node.outputs:
            if s.enabled and s.type in {"VALUE", "INT", "BOOLEAN", "VECTOR", "RGBA", "ROTATION", "MATRIX"}:
                self.store("probe_" + s.name.lower().replace(" ", "_"), s, domain)

    def finish(self, geometry=None):
        L(self.tree, self.geometry if geometry is None else geometry, self.output.inputs[0])
        return self


FIELD_TYPES = ("FLOAT", "INT", "BOOLEAN", "FLOAT_VECTOR", "FLOAT_COLOR", "QUATERNION", "FLOAT4X4")
GRID_SAMPLES = ((0, 0, 0), (0.23, 0.1, 0), (0.74, 0, 0.15), (0.99, 0, 0),
                (1.16, -0.2, 0), (-1.3, -0.3, 0.4), (2.1, 1.9, 1.7))


def set_typed(case, node, key, second=False, linked=False):
    s = case.socket(node.inputs, key)
    hi = 2 if second else 1
    if s.type == "MATRIX":
        value = case.matrix(hi)
    elif s.type == "GEOMETRY":
        value = case.cube((hi, 1, 1))
    elif linked:
        value = {
            "VALUE": lambda: case.math("ADD", case.index, hi * 0.3),
            "INT": lambda: case.math("ADD", case.index, hi * 2),
            "BOOLEAN": lambda: case.compare("GREATER_THAN", case.index, hi),
            "VECTOR": lambda: case.vec(case.index, hi, -hi),
            "RGBA": lambda: case.node("FunctionNodeCombineColor", {"Red": case.index, "Alpha": 0.3 * hi}).outputs[0],
            "ROTATION": lambda: case.node("FunctionNodeEulerToRotation", {"Euler": case.vec(0, hi * 0.1, case.index)}).outputs[0],
            "STRING": lambda: case.node("FunctionNodeInputString", string="B" if second else "Aa").outputs[0],
        }.get(s.type, lambda: None)()
    else:
        value = None
    if value is not None:
        L(case.tree, value, s)
    elif s.type in {"OBJECT", "MATERIAL", "COLLECTION", "IMAGE"}:
        if s.type == "MATERIAL":
            s.default_value = bpy.data.materials.get(f"Parity {hi}") or bpy.data.materials.new(f"Parity {hi}")
        elif s.type == "IMAGE":
            s.default_value = bpy.data.images.get(f"Parity {hi}") or bpy.data.images.new(f"Parity {hi}", hi + 1, 1)
        else:
            name = f"Switch source {hi}"
            obj = bpy.data.objects.get(name)
            if obj is None:
                mesh = bpy.data.meshes.new(name)
                mesh.from_pydata([(hi, 0, 0)], [], [])
                obj = bpy.data.objects.new(name, mesh)
                collection = bpy.data.collections.new(name)
                sc.collection.children.link(collection)
                collection.objects.link(obj)
            s.default_value = obj if s.type == "OBJECT" else obj.users_collection[0]
    elif s.type in {"VALUE", "INT", "BOOLEAN", "VECTOR", "RGBA", "ROTATION", "STRING"}:
        s.default_value = {
            "VALUE": hi * 0.6, "INT": hi * 3, "BOOLEAN": second, "VECTOR": (hi, -0.3, 0.45),
            "RGBA": (0.1, 0.3 * hi, 0.9, 0.25 * hi), "ROTATION": (0.15, 0.3 * hi, -0.2),
            "STRING": "B" if second else "Aa",
        }[s.type]


def observe_switch(case, out):
    if out.type == "GEOMETRY":
        case.geometry = out
    elif out.type == "STRING":
        length = case.node("FunctionNodeStringLength", {"String": out}).outputs[0]
        case.store("probe_length", length)
    elif out.type == "OBJECT":
        case.geometry = case.node("GeometryNodeObjectInfo", {"Object": out}).outputs["Geometry"]
    elif out.type == "COLLECTION":
        case.geometry = case.node("GeometryNodeCollectionInfo", {"Collection": out}).outputs[0]
    elif out.type == "MATERIAL":
        case.geometry = case.node("GeometryNodeSetMaterial", {"Geometry": case.geometry, "Material": out}).outputs[0]
    elif out.type == "IMAGE":
        case.fields(case.node("GeometryNodeImageInfo", {"Image": out}))
    else:
        case.store("probe_value", out)


def switch_cases():
    # The first seven are fields; strings and datablocks only permit a single
    # control value. Geometries use distinguishable input topology/positions.
    fields = ("FLOAT", "INT", "BOOLEAN", "VECTOR", "RGBA", "ROTATION", "MATRIX")
    for kind, setting in (("Switch", "input_type"), ("IndexSwitch", "data_type"), ("MenuSwitch", "data_type")):
        for typ in fields + ("STRING", "GEOMETRY", "OBJECT", "COLLECTION", "MATERIAL", "IMAGE"):
            modes = ("default", "field", "other") if kind != "MenuSwitch" and typ in fields else ("default", "other")
            for mode in modes:
                c = Case(f"{kind}_{typ}_{mode}")
                n = c.node("GeometryNode" + kind,
                           {{"Switch": "Switch", "IndexSwitch": "Index", "MenuSwitch": "Menu"}[kind]:
                            (c.selection if kind == "Switch" else c.index) if mode == "field" else
                            ("B" if mode == "other" else "A") if kind == "MenuSwitch" else
                            (1 if mode == "other" else 0) if kind == "IndexSwitch" else mode == "other"},
                           **{setting: typ})
                for second, slot in enumerate((1, 2)):
                    set_typed(c, n, slot, bool(second), mode in {"field", "other"})
                observe_switch(c, n.outputs[0])
                if kind == "MenuSwitch":
                    c.store("probe_selected", n.outputs["B"])
                yield c.finish()


def curve_cases():
    for typ in ("curve", "bezier", "catmull", "nurbs"):
        for mode in ("Count", "Length", "Evaluated"):
            for linked in (False, True):
                c = Case(f"Resample_{typ}_{mode}_{int(linked)}", typ)
                args = {"Curve": c.geometry, "Mode": mode, "Selection": c.selection if linked else True}
                if mode == "Count":
                    args["Count"] = c.math("ADD", c.index, 2) if linked else 3
                elif mode == "Length":
                    args["Length"] = c.math("ADD", c.math("MULTIPLY", c.index, 0.2), 0.65) if linked else 0.65
                yield c.finish(c.node("GeometryNodeResampleCurve", args, keep_last_segment=linked).outputs[0])
        for mode in ("FACTOR", "LENGTH"):
            for linked in (False, True):
                c = Case(f"Trim_{typ}_{mode}_{int(linked)}", typ)
                suffix = "_001" if mode == "LENGTH" else ""
                args = {"Curve": c.geometry, "Selection": c.selection if linked else True,
                        "Start" + suffix: c.math("ADD", c.math("MULTIPLY", c.index, 0.1), 0.15) if linked else 0.2,
                        "End" + suffix: c.math("SUBTRACT", 0.9, c.math("MULTIPLY", c.index, 0.12)) if linked else 0.8}
                yield c.finish(c.node("GeometryNodeTrimCurve", args, mode=mode).outputs[0])
        for linked in (False, True):
            c = Case(f"Subdivide_{typ}_{int(linked)}", typ)
            args = {"Curve": c.geometry, "Cuts": c.math("MODULO", c.index, 3) if linked else 2}
            yield c.finish(c.node("GeometryNodeSubdivideCurve", args).outputs[0])
    for mode in ("COUNT", "LENGTH", "EVALUATED"):
        c = Case("CurveToPoints_" + mode, "bezier")
        args = {"Curve": c.geometry}
        args.update({"Count": c.math("ADD", c.index, 2)} if mode == "COUNT" else {"Length": 0.7} if mode == "LENGTH" else {})
        n = c.node("GeometryNodeCurveToPoints", args, mode=mode)
        c.geometry = n.outputs[0]
        c.fields(n)
        yield c.finish()
    for mode in ("FACTOR", "LENGTH"):
        for typ in FIELD_TYPES:
            for all_curves in (False, True):
                c = Case(f"SampleCurve_{mode}_{typ}_{int(all_curves)}")
                n = c.node("GeometryNodeSampleCurve", {
                    "Curves": c.curves("bezier"), mode.title(): c.math("MULTIPLY", c.index, 0.19)},
                    mode=mode, data_type=typ, use_all_curves=all_curves)
                if not all_curves:
                    L(c.tree, c.index, n.inputs["Curve Index"])
                set_typed(c, n, "Value", linked=True)
                c.fields(n)
                yield c.finish()


def normal_and_primitive_cases():
    for kind, settings in (
        ("MeshCircle", {"fill_type": ("NONE", "NGON", "TRIANGLE_FAN")}),
        ("MeshCone", {"fill_type": ("NONE", "NGON", "TRIANGLE_FAN")}),
        ("MeshCylinder", {"fill_type": ("NONE", "NGON", "TRIANGLE_FAN")}),
        ("MeshCube", {}), ("MeshGrid", {}), ("MeshIcoSphere", {}), ("MeshUVSphere", {}),
        ("MeshLine", {"mode": ("OFFSET", "END_POINTS"), "count_mode": ("TOTAL", "RESOLUTION")}),
    ):
        from itertools import product
        for values in product(*settings.values()):
            for linked in (False, True):
                c = Case("_".join((kind, *values, str(int(linked)))))
                modes = dict(zip(settings, values))
                n = c.node("GeometryNode" + kind, **modes)
                args = {
                    "Vertices": 5, "Side Segments": 2, "Fill Segments": 2, "Radius Top": 0.3,
                    "Segments": 6, "Rings": 4, "Subdivisions": 2 if linked else 1,
                    "Vertices X": 3, "Vertices Y": 4, "Count": 4, "Resolution": 0.4,
                    "Start Location": (0.2, -0.3, 0.1), "Offset": (0.2, 0.5, 1.0),
                }
                for s in n.inputs:
                    if s.enabled and s.name in args:
                        s.default_value = args[s.name]
                c.geometry = n.outputs[0]
                if linked:
                    for output, domain in (("UV Map", "CORNER"), ("Top", "FACE"),
                                           ("Bottom", "FACE"), ("Side", "FACE")):
                        if output in n.outputs:
                            c.store("probe_" + output.lower().replace(" ", "_"), n.outputs[output], domain)
                yield c.finish()
    for mode in ("SHARPNESS", "FREE", "TANGENT_SPACE"):
        for domain in (("POINT", "EDGE", "FACE", "CORNER") if mode == "SHARPNESS" else
                       ("POINT", "FACE", "CORNER") if mode == "FREE" else ("CORNER",)):
            for legacy in (False, True):
                c = Case(f"SetMeshNormal_{mode}_{domain}_{int(legacy)}")
                n = c.node("GeometryNodeSetMeshNormal", {"Mesh": c.geometry},
                           mode=mode, domain=domain if domain != "EDGE" else "POINT")
                if mode == "SHARPNESS":
                    for k in ("Edge Sharpness", "Face Sharpness"):
                        L(c.tree, c.selection, n.inputs[k])
                    n.inputs["Remove Custom"].default_value = not legacy
                else:
                    L(c.tree, c.vec(0.3, c.math("MULTIPLY", c.index, 0.07), 0.9), n.inputs["Custom Normal"])
                c.geometry = n.outputs[0]
                c.fields(c.node("GeometryNodeInputNormal", legacy_corner_normals=legacy), domain)
                yield c.finish()
    for legacy in (False, True):
        for domain in ("POINT", "EDGE", "FACE", "CORNER"):
            c = Case(f"InputNormal_{domain}_{int(legacy)}")
            c.fields(c.node("GeometryNodeInputNormal", legacy_corner_normals=legacy), domain)
            yield c.finish()
    for mode in ("All", "Connected"):
        for linked in (False, True):
            c = Case(f"Weld_{mode}_{int(linked)}")
            m = c.obj.data
            m.clear_geometry()
            m.from_pydata([(0,0,0),(1,0,0),(1,1,0),(0,1,0),(1.00001,0,0),
                           (2,0,0),(2,1,1),(1,1,0)], [(1,4), (2,7)], [(0,1,2,3),(4,5,6,7)])
            for p in m.polygons:
                p.use_smooth = True
            m.normals_split_custom_set([(0.4, 0.1, 0.9)] * 4 + [(0.3, -0.4, 0.8)] * 4)
            c.geometry = c.node("GeometryNodeMergeByDistance", {
                "Geometry": c.geometry, "Mode": mode, "Distance": 0.001,
                "Selection": c.selection if linked else True}).outputs[0]
            c.fields(c.node("GeometryNodeInputNormal", legacy_corner_normals=True), "CORNER")
            yield c.finish()

def field_cases():
    for kind, settings, args in (
        ("FunctionNodeAlignRotationToVector", {"axis": ("X", "Y", "Z"), "pivot_axis": ("AUTO", "X", "Y", "Z")},
         {"Rotation": (0.1, 0.2, -0.4), "Vector": (0.5, 1, 0.6), "Factor": 0.7}),
        ("FunctionNodeRotateRotation", {"rotation_space": ("GLOBAL", "LOCAL")},
         {"Rotation": (0.2, 0.5, 0.4), "Rotate By": (0.7, -0.3, 0.15)}),
        ("FunctionNodeInvertMatrix", {}, {"Matrix": 1}),
        ("FunctionNodeMatrixMultiply", {}, {"Matrix": 1, "Matrix_001": 2}),
        ("FunctionNodeTransformPoint", {}, {"Vector": (0.4, -0.2, 1), "Transform": 2}),
        ("FunctionNodeTransformDirection", {}, {"Direction": (0.4, -0.2, 1), "Transform": 2}),
        ("ShaderNodeMix", {"data_type": ("FLOAT", "VECTOR", "RGBA", "ROTATION")}, {}),
        ("ShaderNodeTexNoise", {"noise_dimensions": ("1D", "2D", "3D", "4D"),
                                "noise_type": ("MULTIFRACTAL","RIDGED_MULTIFRACTAL","HYBRID_MULTIFRACTAL","FBM","HETERO_TERRAIN")}, {}),
        ("ShaderNodeTexVoronoi", {"voronoi_dimensions": ("1D", "2D", "3D", "4D"),
                                  "feature": ("F1", "F2", "SMOOTH_F1", "DISTANCE_TO_EDGE", "N_SPHERE_RADIUS")}, {}),
        ("ShaderNodeTexWave", {"wave_type": ("BANDS", "RINGS"), "wave_profile": ("SIN", "SAW", "TRI")}, {"Distortion": 0.25}),
        ("ShaderNodeVectorRotate", {"rotation_type": ("AXIS_ANGLE", "X_AXIS", "Y_AXIS", "Z_AXIS", "EULER_XYZ")}, {}),
    ):
        from itertools import product
        for modes in product(*settings.values()):
            label = "_".join((kind.removeprefix("FunctionNode").removeprefix("ShaderNode"), *modes))
            c = Case(label)
            n = c.node(kind, **dict(zip(settings, modes)))
            for key, value in args.items():
                s = c.socket(n.inputs, key)
                if s.type == "MATRIX":
                    L(c.tree, c.matrix(value), s)
                else:
                    s.default_value = value
            for s in n.inputs:
                if s.enabled and s.identifier not in args and s.name not in args:
                    if kind == "ShaderNodeMix" and s.name in {"A", "B"}:
                        set_typed(c, n, s.identifier, s.name == "B", True)
                    elif s.name in {"Vector", "Direction"}:
                        L(c.tree, c.vec(c.math("ADD", c.index, 0.13), -0.73, 0.37), s)
                    elif s.name in {"W", "Angle"}:
                        s.default_value = 0.41
            c.fields(n)
            yield c.finish()

    for node, domains, types in (
        ("AccumulateField", ("POINT","EDGE","FACE","CORNER","CURVE","INSTANCE"),
         ("FLOAT","INT","FLOAT_VECTOR","TRANSFORM")),
        ("FieldAtIndex", ("POINT","EDGE","FACE","CORNER","CURVE","INSTANCE"), FIELD_TYPES),
        ("FieldOnDomain", ("POINT","EDGE","FACE","CORNER","CURVE","INSTANCE"), FIELD_TYPES),
        ("Raycast", (None,), FIELD_TYPES),
        ("SampleNearestSurface", (None,), FIELD_TYPES),
    ):
        for domain in domains:
            for typ in types:
                modes = ("Interpolated", "Nearest") if node == "Raycast" else (None,)
                for mode in modes:
                    label = "_".join(str(s) for s in (node, domain, typ, mode) if s)
                    c = Case(label, {"CURVE": "curve", "INSTANCE": "instances"}.get(domain, "mesh"))
                    settings = {"data_type": typ}
                    if domain:
                        settings["domain"] = domain
                    args = {}
                    if node == "AccumulateField":
                        args["Group ID"] = c.math("MODULO", c.index, 2)
                    elif node == "FieldAtIndex":
                        args["Index"] = c.math("SUBTRACT", 2, c.index)
                    elif node == "Raycast":
                        args = {"Target Geometry": c.cube(), "Source Position": c.vec(c.math("MULTIPLY", c.index, 0.4), 0, 3),
                                "Ray Direction": (0, 0, -1), "Ray Length": 5, "Interpolation": mode}
                    elif node == "SampleNearestSurface":
                        args = {"Mesh": c.cube(), "Sample Position": c.vec(c.math("MULTIPLY", c.index, 0.4), 0, 0.8)}
                    n = c.node("GeometryNode" + node, args, **settings)
                    set_typed(c, n, "Attribute" if node == "Raycast" else "Value", linked=True)
                    c.fields(n, domain if domain not in {None, "CURVE"} else "POINT")
                    yield c.finish()

    for node, source, domain, args in (
        ("InputID", "mesh", "POINT", {}), ("InputID", "instances", "INSTANCE", {}),
        ("InputMaterialIndex", "mesh", "FACE", {}), ("InputMeshEdgeAngle", "mesh", "EDGE", {}),
        ("InputMeshIsland", "mesh", "POINT", {}), ("InputRadius", "curve", "POINT", {}),
        ("InputRadius", "points", "POINT", {}), ("CurveOfPoint", "curve", "POINT", {"Point Index": "index"}),
        ("PointsOfCurve", "curve", "CURVE", {"Curve Index": "index", "Weights": "index", "Sort Index": 1}),
        ("SplineLength", "bezier", "CURVE", {}), ("SplineLength", "curve", "POINT", {}),
        ("CurveLength", "bezier", "CURVE", {"Curve": "geometry"}),
    ):
        c = Case(f"{node}_{source}_{domain}", source)
        if node == "InputMaterialIndex":
            for hi in (1, 2):
                c.obj.data.materials.append(bpy.data.materials.get(f"Parity {hi}") or bpy.data.materials.new(f"Parity {hi}"))
            c.obj.data.polygons[1].material_index = 1
        if node == "InputID":
            c.geometry = c.node("GeometryNodeSetID", {"Geometry": c.geometry, "Selection": c.selection,
                                                    "ID": c.math("ADD", c.index, 7)}).outputs[0]
        n = c.node("GeometryNode" + node, {k: c.index if v == "index" else c.geometry if v == "geometry" else v for k, v in args.items()})
        c.fields(n, domain)
        yield c.finish()

    for mode in ("POINTS", "EDGES", "FACES"):
        c = Case("Proximity_" + mode)
        n = c.node("GeometryNodeProximity", {"Geometry": c.cube(), "Sample Position": c.pos},
                   target_element=mode)
        c.fields(n)
        yield c.finish()


def component_cases():
    for target, sources in (
        ("BoundBox", ("curve", "points", "instances")), ("DualMesh", ("mesh",)),
        ("DuplicateElements", ("POINT", "EDGE", "FACE", "SPLINE", "INSTANCE")),
        ("MeshToPoints", ("VERTICES", "EDGES", "FACES", "CORNERS")),
        ("RotateInstances", ("instances",)), ("ScaleInstances", ("instances",)),
        ("ReverseCurve", ("bezier", "catmull")), ("SetCurveNormal", ("bezier",)),
        ("SetCurveTilt", ("bezier",)), ("SetSplineCyclic", ("bezier",)),
        ("SetSplineResolution", ("bezier",)), ("SetID", ("mesh", "instances", "points")),
        ("PointsToCurves", ("points",)), ("Points", ("mesh",)), ("CurveToMesh", ("bezier",)),
        ("InterpolateCurves", ("curve",)), ("FillCurve", ("mesh",)), ("RemoveAttribute", ("mesh",)),
    ):
        for mode in sources:
            for linked in (False, True):
                source = {"SPLINE": "curve", "INSTANCE": "instances"}.get(mode, mode.lower())
                c = Case(f"{target}_{mode}_{int(linked)}", source)
                sel = c.selection if linked else True
                settings = {}
                if target == "BoundBox":
                    args = {"Geometry": c.geometry, "Use Radius": linked}
                elif target == "DualMesh":
                    args = {"Mesh": c.geometry, "Keep Boundaries": linked}
                elif target == "DuplicateElements":
                    settings["domain"] = mode
                    args = {"Geometry": c.geometry, "Selection": sel, "Amount": c.math("MODULO", c.index, 3) if linked else 2}
                elif target == "MeshToPoints":
                    settings["mode"] = mode
                    args = {"Mesh": c.geometry, "Selection": sel, "Radius": 0.4}
                elif target in {"RotateInstances", "ScaleInstances"}:
                    args = {"Instances": c.geometry, "Selection": sel, "Local Space": linked}
                    args.update({"Rotation": (0.2, -0.4, 0.9), "Pivot Point": (1, 0.5, -0.2)} if target == "RotateInstances"
                                else {"Scale": (2, 1, 0.5), "Center": (1, 0.5, -0.2)})
                elif target in {"ReverseCurve", "SetCurveNormal", "SetCurveTilt", "SetSplineCyclic", "SetSplineResolution"}:
                    args = {"Curve": c.geometry, "Selection": sel}
                    args.update({"SetCurveNormal": {"Mode": "Free" if linked else "Z Up", "Normal": (0.6, 0, 0.8)},
                                 "SetCurveTilt": {"Tilt": 0.7}, "SetSplineCyclic": {"Cyclic": True},
                                 "SetSplineResolution": {"Resolution": 5}}.get(target, {}))
                elif target == "SetID":
                    args = {"Geometry": c.geometry, "Selection": sel, "ID": c.math("ADD", c.index, 9) if linked else 7}
                elif target == "PointsToCurves":
                    value = c.math("MULTIPLY", c.index, -1)
                    args = {"Points": c.geometry, "Curve Group ID": c.math("MODULO", c.index, 2), "Weight": value if linked else 0.0}
                elif target == "Points":
                    args = {"Count": 4, "Position": c.vec(c.index, 1, -1) if linked else (1, 2, 3), "Radius": 0.4}
                elif target == "CurveToMesh":
                    profile = c.node("GeometryNodeCurvePrimitiveCircle", {"Resolution": 4, "Radius": 0.2}).outputs[0]
                    args = {"Curve": c.geometry, "Profile Curve": profile, "Fill Caps": linked,
                            "Scale": c.math("MULTIPLY", c.index, 0.1) if linked else 1}
                elif target == "InterpolateCurves":
                    group = c.math("MODULO", c.index, 2) if linked else 0
                    args = {"Guide Curves": c.geometry, "Points": c.points(), "Guide Group ID": group,
                            "Point Group ID": group, "Max Neighbors": 2}
                elif target == "FillCurve":
                    mesh = c.node("GeometryNodeMeshCircle", {"Vertices": 5, "Radius": 1.0}).outputs[0]
                    a = c.node("GeometryNodeMeshToCurve", {"Mesh": mesh}).outputs[0]
                    b = c.node("GeometryNodeTransform", {"Geometry": a, "Translation": (0.7, 0, 0)}).outputs[0]
                    args = {"Curve": c.join(a, b), "Mode": "N-gons" if linked else "Triangles",
                            "Fill Rule": "Non-Zero" if linked else "Even-Odd"}
                else:
                    c.store("match1", c.index)
                    c.store("match2", c.pos)
                    c.store("keep", c.selection)
                    args = {"Geometry": c.geometry, "Name": "match*" if linked else "match1",
                            "Pattern Mode": "Wildcard" if linked else "Exact"}
                n = c.node("GeometryNode" + target, args, **settings)
                if target == "BoundBox":
                    original = c.geometry
                    c.fields(n)
                    c.geometry = c.join(c.geometry, n.outputs[0])
                else:
                    c.geometry = n.outputs[0]
                    if target == "DuplicateElements":
                        c.fields(n, {"SPLINE": "CURVE"}.get(mode, mode))
                    if target == "InterpolateCurves":
                        c.fields(n, "CURVE")
                yield c.finish()
    for mode in ("RADIUS", "POINTS"):
        for degenerate in (False, True):
            c = Case(f"CurvePrimitiveCircle_{mode}_{int(degenerate)}")
            args = ({"Point 1": (0, 0, 0), "Point 2": (1, 0, 0), "Point 3": (2, 0, 0) if degenerate else (1, 1, 0)}
                    if mode == "POINTS" else {"Radius": 0 if degenerate else 1.0})
            args["Resolution"] = 5
            yield c.finish(c.node("GeometryNodeCurvePrimitiveCircle", args, mode=mode).outputs[0])


def sdf(case, shift=0):
    mesh = case.cube()
    if shift:
        mesh = case.node("GeometryNodeTransform", {"Geometry": mesh, "Translation": (shift, 0, 0)}).outputs[0]
    return case.node("GeometryNodeMeshToSDFGrid", {"Mesh": mesh, "Voxel Size": 0.25, "Band Width": 3}).outputs[0]


def store_grid(case, grid):
    return case.node("GeometryNodeStoreNamedGrid", {"Name": "density", "Grid": grid}).outputs[0]


def name_grid(case, volume, remove=False):
    return case.node("GeometryNodeGetNamedGrid", {"Volume": volume, "Name": "density", "Remove": remove})


def sample_grid(case, grid, mode="Trilinear"):
    # Evaluate the field on a deterministic mesh of probe positions, not
    # on whatever mesh a node happens to extract from the volume.
    mesh = case.obj.data
    mesh.clear_geometry()
    mesh.from_pydata(GRID_SAMPLES, [], [])
    sample = case.node("GeometryNodeSampleGrid", {"Grid": grid, "Position": case.pos, "Interpolation": mode})
    case.store("probe_grid", sample.outputs[0])
    return case.geometry


def volume_cases():
    for kind, variants in (
        ("VolumeCube", ("density", "constant", "degenerate")),
        ("PointsToVolume", ("Size", "Amount")),
        ("MeshToVolume", ("Size", "Amount")),
        ("MeshToDensityGrid", ("sample",)),
        ("PointsToSDFGrid", ("constant", "field")),
        ("SDFGridBoolean", ("UNION", "INTERSECT", "DIFFERENCE")),
        *[("SDFGrid" + k, (1, 2)) for k in ("Offset", "Fillet", "Laplacian", "Mean", "MeanCurvature", "Median")],
        ("GridInfo", ("sample",)), ("GridToPoints", ("sample",)),
        ("SetGridTransform", ("sample",)), ("SetGridBackground", ("keep", "update")),
        ("SampleGrid", ("Nearest Neighbor", "Trilinear", "Triquadratic", "Tricubic")), ("SampleGridIndex", ("sample",)),
        ("GetNamedGrid", ("keep", "remove")), ("StoreNamedGrid", ("sample",)),
    ):
        for variant in variants:
            as_mesh = kind in {"VolumeCube", "PointsToVolume", "MeshToVolume", "SDFGridBoolean"} and variant != "degenerate"
            for sub in (("sample", "mesh", "adapt") if as_mesh else ("sample",)):
                label = f"{kind}_{variant}_{sub}"
                c = Case(label, voxel=0.25 if sub != "sample" else None,
                         baseline=f"{kind}_{variant}_mesh" if sub == "adapt" else None)
                volume = grid = None
                if kind == "VolumeCube":
                    distance = c.node("ShaderNodeVectorMath", {0: c.pos}, operation="LENGTH").outputs["Value"]
                    args = {"Min": (-1,-1,-1), "Max": (1,1,1), "Density": 1.0 if variant == "constant" else c.math("SUBTRACT", 1, distance),
                            "Resolution X": 1 if variant == "degenerate" else 9, "Resolution Y": 9, "Resolution Z": 9}
                    volume = c.node("GeometryNodeVolumeCube", args).outputs[0]
                elif kind in {"PointsToVolume", "MeshToVolume"}:
                    args = {"Resolution Mode": variant, "Voxel Size": 0.25, "Voxel Amount": 10, "Density": 1.0}
                    if kind == "PointsToVolume":
                        args.update({"Points": c.node("GeometryNodePoints", {"Count": 1}).outputs[0], "Radius": 1.0})
                    else:
                        args.update({"Mesh": c.cube(), "Interior Band Width": 0.5})
                    volume = c.node("GeometryNode" + kind, args).outputs[0]
                elif kind == "MeshToDensityGrid":
                    grid = c.node("GeometryNodeMeshToDensityGrid", {"Mesh": c.cube(), "Voxel Size": 0.25,
                                                                   "Density": 1.0, "Gradient Width": 0.3}).outputs[0]
                elif kind == "PointsToSDFGrid":
                    points = c.node("GeometryNodePoints", {"Count": 2, "Position": c.vec(c.index, 0, 0)}).outputs[0]
                    grid = c.node("GeometryNodePointsToSDFGrid", {"Points": points, "Voxel Size": 0.25, "Radius":
                                  c.math("ADD", 0.7, c.math("MULTIPLY", c.index, 0.2)) if variant == "field" else 0.8}).outputs[0]
                else:
                    base = sdf(c)
                    if kind == "SDFGridBoolean":
                        n = c.node("GeometryNodeSDFGridBoolean", operation=variant)
                        if variant == "DIFFERENCE":
                            L(c.tree, base, n.inputs["Grid 1"])
                        else:
                            L(c.tree, base, n.inputs["Grid 2"])
                        L(c.tree, sdf(c, 0.75), n.inputs["Grid 2"])
                        grid = n.outputs[0]
                    elif kind.startswith("SDFGrid"):
                        props = {"Distance": 0.15 * variant} if kind.endswith("Offset") else {"Iterations": variant}
                        grid = c.node("GeometryNode" + kind, {"Grid": base, **props}).outputs[0]
                    elif kind == "GridInfo":
                        n = c.node("GeometryNodeGridInfo", {"Grid": base})
                        c.fields(n)
                        grid = base
                    elif kind == "GridToPoints":
                        # 3x3x3 output with distinguishable position and voxel indices.
                        small = c.node("GeometryNodeVolumeCube", {"Min": (-0.25,)*3, "Max": (0.25,)*3,
                                       "Resolution X": 3, "Resolution Y": 3, "Resolution Z": 3, "Density": 0.8}).outputs[0]
                        n = c.node("GeometryNodeGridToPoints", {"Grid": name_grid(c, small).outputs["Grid"]})
                        c.geometry = n.outputs[0]
                        c.fields(n)
                        yield c.finish()
                        continue
                    elif kind == "SetGridTransform":
                        n = c.node("GeometryNodeSetGridTransform", {"Grid": base, "Transform": c.matrix(1)})
                        c.store("probe_valid", n.outputs["Is Valid"])
                        grid = n.outputs["Grid"]
                    elif kind == "SetGridBackground":
                        grid = c.node("GeometryNodeSetGridBackground", {"Grid": base, "Background": 2.1,
                                      "Update Inactive": variant == "update"}).outputs[0]
                    elif kind == "GetNamedGrid":
                        n = name_grid(c, store_grid(c, base), variant == "remove")
                        yield c.finish(c.join(sample_grid(c, n.outputs["Grid"]), n.outputs["Volume"]))
                        continue
                    elif kind == "SampleGridIndex":
                        n = c.node("GeometryNodeSampleGridIndex", {"Grid": base, "X": c.index, "Y": -1, "Z": 2})
                        c.fields(n)
                        yield c.finish()
                        continue
                    else:
                        grid = base
                if sub == "sample":
                    if grid is None:
                        grid = name_grid(c, volume).outputs["Grid"]
                    observation = sample_grid(c, grid, variant if kind == "SampleGrid" else "Trilinear")
                    if kind not in {"SampleGrid", "SetGridTransform", "SetGridBackground", "GridInfo"}:
                        observation = c.join(observation, volume if volume is not None else store_grid(c, grid))
                    yield c.finish(observation)
                elif grid is not None:
                    yield c.finish(c.node("GeometryNodeGridToMesh", {"Grid": grid, "Threshold": 0,
                                       "Adaptivity": 0.35 if sub == "adapt" else 0.0}).outputs[0])
                else:
                    yield c.finish(c.node("GeometryNodeVolumeToMesh", {"Volume": volume, "Threshold": 0.5,
                                       "Adaptivity": 0.35 if sub == "adapt" else 0.0}).outputs[0])
    for mode in ("Grid", "Size", "Amount"):
        for adapt in (0.0, 0.55):
            c = Case(f"VolumeToMesh_{mode}_{adapt}", voxel=0.25,
                     baseline=f"VolumeToMesh_{mode}_0.0" if adapt else None)
            vol = store_grid(c, sdf(c))
            yield c.finish(c.node("GeometryNodeVolumeToMesh", {"Volume": vol, "Threshold": 0,
                                "Resolution Mode": mode, "Voxel Size": 0.2, "Voxel Amount": 12,
                                "Adaptivity": adapt}).outputs[0])


def oracle_value(value):
    if isinstance(value, float):
        return value if math.isfinite(value) else str(value)
    if isinstance(value, (bool, int, str)):
        return value
    return [oracle_value(v) for v in value]


def attrs(component):
    parts = {}
    # Topology and position are already represented separately. Internal
    # generated layers are not named fields; preserve the actual public ones.
    for a in component.attributes:
        if a.name in {"position", ".edge_verts", ".corner_vert", ".corner_edge"} or a.name.startswith((".a", ".select")):
            continue
        f = {"FLOAT_VECTOR": "vector", "FLOAT2": "vector", "FLOAT_COLOR": "color", "BYTE_COLOR": "color",
             "INT16_2D": "value", "INT32_2D": "value"}.get(a.data_type, "value")
        parts[a.name] = [a.domain, a.data_type, [oracle_value(getattr(v, f)) for v in a.data]]
    return parts


def geometry_oracle(g):
    result = {}
    for kind, data in (("mesh", g.mesh), ("curve", g.curves), ("points", g.pointcloud),
                       ("instances", g.instances_pointcloud()), ("volume", g.volume)):
        if data is None or (kind == "mesh" and not data.vertices and not data.materials and
                            not any(a.name.startswith("probe_") for a in data.attributes)):
            # A mesh object with no evaluated mesh still exposes its empty
            # carrier mesh through the modifier's object data.
            continue
        if kind == "volume":
            result[kind] = {"grids": {v.name: [v.data_type, oracle_value(v.matrix_object)] for v in data.grids}}
            continue
        d = {"attrs": attrs(data)}
        if kind == "instances":
            d["transforms"] = d["attrs"].pop("instance_transform", [None, None, []])[2]
            d["handles"] = d["attrs"].pop(".reference_index", [None, None, []])[2]
            d["refs"] = [geometry_oracle(ref) if isinstance(ref, bpy.types.GeometrySet)
                         else ref.name if hasattr(ref, "name") else None for ref in g.instance_references()]
            d["count"] = len(data.points)
        else:
            d["count"] = len(data.vertices if kind == "mesh" else data.points)
            d["positions"] = [oracle_value(v.position if kind == "curve" else v.co)
                              for v in (data.vertices if kind == "mesh" else data.points)]
            d["materials"] = [m.name if m else None for m in data.materials]
        if kind == "mesh":
            d["edges"] = [list(sorted(e.vertices)) for e in data.edges]
            d["faces"] = [list(p.vertices) for p in data.polygons]
        if kind == "curve":
            d["ends"] = [v.value for v in data.curve_offset_data][1:]
        result[kind] = d
    return result


def write_bulk(out_blend, out_oracle):
    if bpy.app.version != (5, 3, 1):
        raise RuntimeError(f"expected Blender 5.3.1, got {bpy.app.version_string}")
    for obj in list(sc.objects):
        name = obj.name
        bpy.data.objects.remove(obj, do_unlink=True)
        bpy.data.node_groups.remove(bpy.data.node_groups[name + "_NG"])
        bpy.data.meshes.remove(bpy.data.meshes[name + "_M"])
    cases = [c for group in (switch_cases, curve_cases, normal_and_primitive_cases,
                              field_cases, component_cases, volume_cases) for c in group()]
    names = {c.name for c in cases}
    assert len(names) == len(cases) and all(c.obj.name == c.name for c in cases)
    bpy.ops.wm.save_as_mainfile(filepath=out_blend, compress=True)
    # Read the same bytes that Baku reads, including Blender's load-time
    # versioning and any canonicalization applied when saving.
    bpy.ops.wm.open_mainfile(filepath=out_blend)
    dg = bpy.context.evaluated_depsgraph_get()
    oracle = {}
    for c in cases:
        try:
            obj = bpy.data.objects[c.name].evaluated_get(dg)
            oracle[c.name] = {
                "voxel": c.voxel, "baseline": c.baseline,
                "geometry": geometry_oracle(obj.evaluated_geometry()),
            }
        except Exception as exc:
            raise RuntimeError(f"snapshot failed for {c.name}") from exc
    with open(out_oracle, "w", encoding="utf-8") as fp:
        json.dump({"blender": bpy.app.build_hash.decode(), "cases": oracle}, fp, separators=(",", ":"), allow_nan=False)
    total = os.path.getsize(out_blend) + os.path.getsize(out_oracle)
    assert total < 2_000_000, total
    print(f"ORACLE_OK {len(cases)} cases, {total} bytes")

# Save at frame 1. Outputs are explicit so the comparison can use a managed directory.
argv = sys.argv[sys.argv.index("--") + 1:]
if argv[0] == "--bulk":
    write_bulk(*map(os.path.abspath, argv[1:]))
    sys.exit()
out_blend, out_oracle = map(os.path.abspath, argv)
bpy.ops.wm.save_as_mainfile(filepath=out_blend, compress=True)

# Record Blender 5.3.1 oracle
oracle = {}
dg = bpy.context.evaluated_depsgraph_get()
for obj in sorted(sc.objects, key=lambda x: x.name):
    eo = obj.evaluated_get(dg)
    em = eo.to_mesh()
    vs = [tuple(round(c, 5) for c in v.co) for v in em.vertices]
    if vs:
        mn = [min(v[k] for v in vs) for k in range(3)]
        mx = [max(v[k] for v in vs) for k in range(3)]
    else:
        mn = mx = [0,0,0]
    info = {"verts": len(vs), "edges": len(em.edges), "faces": len(em.polygons), "min": mn, "max": mx}
    if len(vs) <= 10:
        info["positions"] = vs
    for an in ("out_f","out_i","out_b","out_c","acc_lead","menu_v","wave","fcurve","ramp","vor"):
        if an in em.attributes:
            a = em.attributes[an]
            if a.data_type == 'FLOAT':
                info[an] = [round(d.value, 5) for d in a.data]
            elif a.data_type == 'INT':
                info[an] = [int(d.value) for d in a.data]
            elif a.data_type == 'BOOLEAN':
                info[an] = [bool(d.value) for d in a.data]
            elif a.data_type == 'FLOAT_COLOR':
                info[an] = [[round(c, 5) for c in d.color] for d in a.data]
    oracle[obj.name] = info
    eo.to_mesh_clear()

# Multi-frame sim oracle
sim_frames = {}
sim_obj = bpy.data.objects["sim_step"]
for f in [1, 2, 3, 4, 5]:
    sc.frame_set(f)
    dg = bpy.context.evaluated_depsgraph_get()
    eo = sim_obj.evaluated_get(dg)
    em = eo.to_mesh()
    sim_frames[str(f)] = [round(c, 6) for c in em.vertices[0].co]
    eo.to_mesh_clear()
oracle["__sim_frames__"] = sim_frames

with open(out_oracle, "w") as fp:
    json.dump(oracle, fp, indent=2)
print("ORACLE_OK", len(oracle), "size=", os.path.getsize(out_blend))
for k, v in oracle.items():
    print(f"  {k}: {json.dumps(v)[:180]}")