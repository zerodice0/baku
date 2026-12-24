"""Run with Blender 5.3.1: blender -b --factory-startup --enable-autoexec -P driver_expression_oracle.py."""

import bpy

scene = bpy.context.scene
obj = bpy.context.object
obj.location.x = 2
obj["driver_result"] = -1.0
fcurve = obj.driver_add('["driver_result"]')
driver = fcurve.driver
driver.use_self = True
variable = driver.variables.new()
variable.name = "x"
variable.targets[0].id = obj
variable.targets[0].data_path = "location[0]"

for expression, simple, valid, expected in [
    ("0x0", False, True, 0),
    ("0x10", False, True, 16),
    ("x**2", False, True, 4),
    ("min(1)", True, True, 1),
    ("min(1,)", False, False, 0),
    ("round(-0.5)", True, True, -1),
    ("round(-0.5, 0)", False, True, 0),
    ("clamp(-0.5)", True, True, 0),
    ("clamp(-0.5, 0.2)", False, False, 0),
    ('noise.noise((1,2,3), "PERLIN_NEW")', False, False, 0),
    ("self.matrix_world.translation.x", False, True, 2),
    ("self.matrix_world.translation[0]", False, True, 2),
    ("bpy.context.scene.frame_current + 100", False, True, 112),
    ("sum([2, frexp(8)[1], gamma(4)])", False, True, 12),
    ("(nextafter(1, 2, steps=3)-1) / ulp(1)", False, True, 3),
]:
    driver.expression = expression
    obj.update_tag()
    scene.frame_set(12)
    got = obj.evaluated_get(bpy.context.evaluated_depsgraph_get())["driver_result"]
    actual = (driver.is_simple_expression, driver.is_valid, got)
    assert actual == (simple, valid, expected), (expression, actual)
    print(expression, actual)
