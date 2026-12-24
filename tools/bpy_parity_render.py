"""Stock fixtures for light and texture subtypes, modifiers and particle settings."""
import json


def fixture(bpy, roots):
    D, C = bpy.data, bpy.context
    col = D.collections["ParityCollection"]
    for kind in ("POINT", "SUN", "SPOT", "AREA"):
        light = D.lights.new(f"ParityLight_{kind}", kind)
        light.use_fake_user = True
        roots[light.bl_rna.identifier] = (f'D.lights["{light.name}"]', None)
    for kind in D.textures["ParityTexture"].bl_rna.properties["type"].enum_items:
        if kind.identifier in {"NONE", "IMAGE"}:
            continue
        texture = D.textures.new(f"ParityTexture_{kind.identifier}", type=kind.identifier)
        texture.use_fake_user = True
        roots[texture.bl_rna.identifier] = (f'D.textures["{texture.name}"]', None)
    roots["ImageTexture"] = roots["Texture"]
    fixtures = {
        "mesh": D.meshes["ParityMesh"],
        "curve": D.curves["ParityCurve"],
        "grease": D.grease_pencils.new("ParityGreasePencilModifiers"),
        "volume": D.volumes.new("ParityVolumeModifiers"),
    }
    mesh_obj = D.objects["ParityMesh"]
    modifier_types = bpy.types.Modifier.bl_rna.properties["type"].enum_items
    for kind in modifier_types:
        token = kind.identifier
        name = f"ParityModifier_{token}"
        if token == "PARTICLE_SYSTEM":
            continue
        if token.startswith("GREASE_PENCIL_") or token == "LINEART":
            hosts = ("grease",)
        elif token in {"MESH_TO_VOLUME", "VOLUME_DISPLACE"}:
            hosts = ("volume",)
        else:
            hosts = ("mesh", "curve")
        for host_type in hosts:
            host = D.objects.new(name, fixtures[host_type])
            col.objects.link(host)
            try:
                modifier = host.modifiers.new(name, token)
            except (RuntimeError, TypeError, ValueError):
                modifier = None
            if modifier is not None:
                modifier.show_viewport = False
                path = f'D.objects[{json.dumps(host.name)}].modifiers[{json.dumps(modifier.name)}]'
                roots[modifier.bl_rna.identifier] = (path, None)
                if token == "SUBSURF":
                    roots["Modifier"] = (path, "Modifier")
                break
            D.objects.remove(host, do_unlink=True)
        else:
            print(f"Parity fixture: modifier {token} could not be created on {', '.join(hosts)}")
    C.view_layer.objects.active = mesh_obj
    bpy.ops.object.particle_system_add()
    system = mesh_obj.particle_systems[-1]
    system.name = "ParityParticles"
    system.settings.name = "ParityParticleSettings"
    modifier = next(m for m in mesh_obj.modifiers if m.type == "PARTICLE_SYSTEM")
    roots[modifier.bl_rna.identifier] = (f'D.objects["ParityMesh"].modifiers[{json.dumps(modifier.name)}]', None)
    roots["ParticleSettings"] = ('D.particles["ParityParticleSettings"]', None)
    roots["ParticleSystem"] = ('D.objects["ParityMesh"].particle_systems["ParityParticles"]', None)
