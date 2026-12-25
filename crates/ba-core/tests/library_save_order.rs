use ba_blend::{Blend, linked::serialize_library_references, linker::library_stream_selected};
use ba_core::dom::{Kind, NativeEngine};
use serde_json::json;
use std::{borrow::Cow, path::Path, process::Command};

#[test]
fn new_local_ids_precede_existing_library_placeholders() -> Result<(), Box<dyn std::error::Error>> {
    let blender = std::env::var_os("BA_TEST_BLENDER");
    let dir = blender.as_ref().map(|_| {
        tempfile::Builder::new().prefix("library-save-order-").tempdir_in(
            std::env::var_os("BA_TEST_ARTIFACT_DIR").expect("set BA_TEST_ARTIFACT_DIR with BA_TEST_BLENDER"),
        )
    }).transpose()?;
    let root = dir.as_ref().map_or(Path::new("/virtual"), |dir| dir.path());
    let paths = [root.join("left.blend"), root.join("right.blend")];
    let names = ["Left Reference", "Right Reference"];
    let mut scene = NativeEngine::new()?;
    let local = serialize_library_references(scene.document())?;
    assert!(matches!(local, Cow::Borrowed(_)));
    assert_eq!(local.as_ref(), scene.exact_save());

    let mut refs = Vec::new();
    for (path, name) in paths.iter().zip(names) {
        let mut source = NativeEngine::new()?;
        source.create_object(name, None)?;
        let bytes = source.exact_save();
        if dir.is_some() { std::fs::write(path, bytes)?; }
        scene.library_json_with_reader("load", &json!({
            "path": path, "link": true, "datablocks": {"objects": [name]},
        }).to_string(), |_| Ok(bytes.to_vec()))?;
        let ob = scene.find(Kind::Object, name)?;
        let collection = scene.ptr(scene.active_scene()?, "collection")?.unwrap();
        if !scene.collection_items(collection, "objects")?.contains(&ob) {
            scene.link_object(collection, ob)?;
        }
        refs.push(ob.old());
    }
    let placeholders = library_stream_selected(scene.document(), &refs)?;
    let mut scene = NativeEngine::from_bytes(&placeholders)?;
    let links: Vec<_> = scene.document().linked_ids().collect();
    assert_eq!(links.len(), 2);
    assert!(links.iter().all(|id| scene.document().get(id.old).unwrap().ty() == "ID"));
    assert_eq!(scene.document().libraries().count(), 2);
    let mesh = scene.create(Kind::Mesh, "New Mesh")?;
    scene.create_object("New Mesh Object", Some(mesh))?;
    let curves = scene.create(Kind::Curves, "New Curves")?;
    scene.create_object("New Curves Object", Some(curves))?;
    let mat = scene.create(Kind::Material, "New Material")?;
    scene.set_json(mat, "use_fake_user", json!(true))?;

    let fixed = serialize_library_references(scene.document())?;
    let reopened = Blend::parse(&fixed)?;
    let end_local = reopened.blocks().iter().find(|b| b.code == *b"LI\0\0").unwrap().start;
    for (code, name) in [("OB", "New Mesh Object"), ("OB", "New Curves Object"), ("ME", "New Mesh"),
        ("CV", "New Curves"), ("MA", "New Material")] {
        let value = reopened.find_id(code, name).unwrap();
        assert_eq!(value.ptr("id.lib"), 0);
        assert!(reopened.block(value.old()).unwrap().start < end_local, "{name} follows a library block");
    }
    for (name, path) in names.into_iter().zip(&paths) {
        let id = reopened.linked_ids().find(|id| id.name == name).unwrap();
        let library = reopened.libraries().find(|lib| lib.old == id.library).unwrap();
        assert_eq!(Path::new(&library.path).file_name(), path.file_name(), "{name}");
    }
    if let (Some(blender), Some(dir)) = (blender, dir) {
        let path = dir.path().join("authored.blend");
        std::fs::write(&path, fixed.as_ref())?;
        let check = r#"import bpy
from pathlib import Path
D = bpy.data
for coll, names in ((D.objects, ('New Mesh Object','New Curves Object')), (D.meshes, ('New Mesh',)), (D.hair_curves, ('New Curves',)), (D.materials, ('New Material',))):
    for name in names:
        assert coll[name].library is None, (name, coll[name].library)
for name, file in (('Left Reference','left.blend'),('Right Reference','right.blend')):
    assert Path(D.objects[name].library.filepath).name == file
"#;
        let output = Command::new(blender).arg("-b").arg(path)
            .args(["--threads", "1", "--python-exit-code", "1", "--python-expr", check])
            .current_dir(dir.path()).env("TMPDIR",dir.path()).output()?;
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    Ok(())
}
