import bpy, json
from mathutils import Vector


def export(file, names):
    layer = bpy.context.view_layer
    before, active = [o for o in layer.objects if o.select_get()], layer.objects.active
    if names:
        missing = [n for n in names if n not in layer.objects]
        if missing:
            raise ValueError("Not in the scene that is open in Blender: " + ", ".join(missing))
        chosen = {o for n in names for o in (layer.objects[n], *layer.objects[n].children_recursive)}
    else:
        chosen = set(before)
        if not chosen:
            raise ValueError("Nothing is selected in Blender. Select the model there, or pass object_names.")

    graph, triangles, corners = bpy.context.evaluated_depsgraph_get(), {}, []
    try:
        for o in layer.objects:
            o.select_set(o in chosen)
        # A hidden object cannot be selected, and the exporter leaves it out.
        for o in [o for o in layer.objects if o.select_get()]:
            if o.type in {"MESH", "CURVE", "SURFACE", "META", "FONT"}:
                shown = o.evaluated_get(graph)
                triangles[o.name] = sum(len(p.vertices) - 2 for p in shown.to_mesh().polygons)
                shown.to_mesh_clear()
                corners += [shown.matrix_world @ Vector(c) for c in shown.bound_box]
        if not triangles:
            raise ValueError("The chosen objects have no visible mesh to export.")
        bpy.ops.export_scene.gltf(filepath=file, export_format="GLB", use_selection=True, export_apply=True, export_animations=False)
    finally:
        for o in layer.objects:
            o.select_set(o in before)
        layer.objects.active = active
    x, y, z = (max(c[i] for c in corners) - min(c[i] for c in corners) for i in range(3))
    # Blender's up is Z, Roblox's is Y.
    return {"triangles": triangles, "size": {"x": round(x, 3), "y": round(z, 3), "z": round(y, 3)}, "blend_file": bpy.data.filepath}


try:
    answer = export(FILE, NAMES)
except Exception as error:
    answer = {"error": str(error)}
print("\nROBLOX " + json.dumps(answer))
