//! Script-side modifier persistence and authored-stack updates.
use crate::Document;
use anyhow::Result;
use serde_json::Value;

mod persist;
pub(crate) use persist::{keeps_stack, write_stacks};

pub(crate) fn apply(doc: &mut Document, name: &str, m: &Value) -> Result<()> {
    let output = ba_shape::modifiers::apply(&|name| doc.mesh(name), name, m)?;
    doc.meshes.iter_mut().find(|object| object.name == name).unwrap().geometry = output.into();
    report_bake(doc, name, m);
    Ok(())
}

/// Record the report only after the authored mesh was successfully changed.
pub(crate) fn report_bake(doc: &mut Document, name: &str, m: &Value) {
    if m["_apply_to_original"] != true { return; }
    let stack = crate::studio::named(&doc.studio["objects"], name)
        .and_then(|record| record["modifiers"].as_array());
    let non_first = stack.and_then(|mods| mods.iter().position(|item| item["name"] == m["name"]))
        .is_some_and(|index| index > 0);
    if non_first {
        doc.warn("Applied modifier was not first, result may not be as expected".into());
    } else if m["_report"] == true {
        if let Some(name) = m["name"].as_str() {
            doc.warn(format!("Applied modifier: {name}"));
        }
    }
}

pub(crate) fn triangulate_polygons(
    doc: &Document,
    name: &str,
    m: &Value,
    faces: &[Vec<u32>],
    uvs: &[[f32; 2]],
) -> Result<ba_core::bmesh::Mesh> {
    ba_shape::modifiers::triangulate_polygons(&|name| doc.mesh(name), name, m, faces, uvs)
}

pub(crate) fn polygon_modifier(doc: &Document, name: &str, m: &Value) -> Result<ba_geonodes_gpu::Modifier> {
    ba_shape::modifiers::polygon_modifier(&|name| doc.mesh(name), name, m)
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};
    use serde_json::json;

    #[test]
    fn parity_modifiers_direct_apply_keeps_authored_cage_and_remaining_stack() -> Result<()> {
        let mut draft = crate::Draft::default();
        let response = crate::vm::run(&mut draft, &json!({"code": r#"
            ba.mesh.from_buffers({name:"Offset",
                positions:[[1,-1,-1],[3,-1,-1],[3,1,-1],[1,1,-1],[1,-1,1],[3,-1,1],[3,1,1],[1,1,1]],
                faces:[[0,3,2,1],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]]});
            const o=C.object;
            const copies=o.modifiers.new("Copies","ARRAY");
            const reflect=o.modifiers.new("Reflect","MIRROR");
            o.modifiers.move(1,0);
            o.modifiers.active=copies;
            const result=bpy.ops.object.modifier_apply({modifier:"Copies"},{object:o});
            reflect.use_pin_to_last=true;
            return [result,o.modifiers.active===reflect,o.modifiers.keys()];
        "#}))?;
        assert_eq!(response["result"], json!([["FINISHED"], true, ["Reflect"]]));
        assert_eq!(response["warnings"], json!(["Applied modifier was not first, result may not be as expected"]));
        let cage = &draft.doc.meshes[0].geometry;
        let (min, max) = cage.local_bounds();
        assert_eq!(cage.positions.len(), 16);
        assert_eq!((min.x, max.x), (1.0, 5.0));
        let faces = crate::polygons::faces(&draft.doc, "Offset")?.unwrap();
        assert_eq!(faces.len(), 12);
        assert!(faces.iter().all(|face| face.len() == 4));
        assert_eq!(draft.doc.studio["objects"][0]["modifiers"][0]["name"], "Reflect");
        let evaluated = crate::studio::evaluated(&draft.doc)?;
        let (min, max) = evaluated.meshes[0].geometry.local_bounds();
        assert_eq!((min.x, max.x), (-5.0, 5.0));
        let (saved, _) = crate::export::blend_document(&draft.doc)?;
        assert_saved_stack(&saved, "Offset", "Reflect", 16)?;
        let temp = tempfile::tempdir()?;
        let archive = temp.path().join("offset.blend");
        std::fs::write(&archive, saved.as_bytes())?;
        crate::vm::run(&mut draft, &json!({"root": temp.path(), "code": r#"
            ba.shape.import("offset.blend", {prefix:"Imported_"});
            ba.session.save({path:"combined.blend"});
        "#}))?;
        let (_, bytes, _) = draft.writes.last().context("missing staged session.save output")?;
        let saved = ba_blend::Blend::from_reader(bytes.as_slice(), 16 * 1024 * 1024)?;
        assert_saved_stack(&saved, "Offset", "Reflect", 16)?;
        assert_saved_stack(&saved, "Imported_Offset", "Reflect", 16)?;
        Ok(())
    }

    fn assert_saved_stack(file: &ba_blend::Blend<'_>, name: &str, modifier: &str, vertices: usize) -> Result<()> {
        let object = file.objects().find(|o| o.name == name).with_context(|| format!("saved object '{name}'"))?;
        assert_eq!(object.modifiers.len(), 1, "{name}");
        assert_eq!((object.modifiers[0].name.as_str(), object.modifiers[0].kind.as_str()), (modifier, "MIRROR"));
        let authored = file.get(object.old).context("saved object record")?;
        let flags = authored.list("modifiers").next().context("saved modifier record")?.int("modifier.flag");
        assert_eq!(flags & ((1 << 2) | (1 << 4)), (1 << 2) | (1 << 4));
        assert_eq!(file.mesh(object.data)?.positions.len(), vertices, "{name}");
        Ok(())
    }

}
