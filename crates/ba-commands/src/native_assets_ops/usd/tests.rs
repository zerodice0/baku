use super::{ImportOptions, Imported, import_stage};
use crate::native_assets_ops::{
    NativeContext,
    export,
    files::{DirectFiles, FileHost, Output},
    import,
    scene::{self, Selection},
};
use ba_core::dom::{Handle, Kind, NativeEngine, ResetSpec};
use ba_protocol::CommandError;
use glam::{Mat4, Vec3};
use serde_json::json;
use std::path::{Path, PathBuf};

const FIXTURE: &str = r#"#usda 1.0
(
    upAxis = "Y"
    metersPerUnit = 0.01
)
def Scope "Looks"
{
    def Material "Red"
    {
        token outputs:surface.connect = </Looks/Red/Surface.outputs:surface>
        def Shader "Surface"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.75, 0.125, 0.25)
            token outputs:surface
        }
    }
    def Material "Blue"
    {
        token outputs:surface.connect = </Looks/Blue/Surface.outputs:surface>
        def Shader "Surface"
        {
            uniform token info:id = "UsdPreviewSurface"
            color3f inputs:diffuseColor = (0.125, 0.25, 0.75)
            token outputs:surface
        }
    }
}
def Xform "Parent" (prepend apiSchemas = ["MaterialBindingAPI"])
{
    double3 xformOp:translate = (100, 200, 300)
    float3 xformOp:scale = (2, 3, 4)
    float xformOp:rotateZ = 90
    uniform token[] xformOpOrder = ["xformOp:translate", "xformOp:rotateZ", "xformOp:scale"]
    rel material:binding = </Looks/Red>
    def Mesh "Panel" (prepend apiSchemas = ["MaterialBindingAPI"])
    {
        double3 xformOp:translate:pivot = (20, 0, 0)
        float xformOp:rotateZ = 90
        uniform token[] xformOpOrder = ["xformOp:translate:pivot", "xformOp:rotateZ", "!invert!xformOp:translate:pivot"]
        uniform token subdivisionScheme = "none"
        point3f[] points = [(0, 0, 0), (100, 0, 0), (100, 200, 0), (0, 200, 0)]
        int[] faceVertexCounts = [3, 3]
        int[] faceVertexIndices = [0, 1, 2, 0, 2, 3]
        normal3f[] normals = [(0, 0, 1)] (interpolation = "constant")
        texCoord2f[] primvars:st = [(0, 0), (1, 0), (1, 1), (0, 1)] (interpolation = "faceVarying")
        int[] primvars:st:indices = [0, 1, 2, 0, 2, 3]
        color3f[] primvars:displayColor = [(1, 0, 0), (0, 0, 1)] (interpolation = "uniform")
        float[] primvars:displayOpacity = [0.5, 1, 0.5, 1] (interpolation = "varying")
        float[] primvars:weight = [1, 2, 3, 4] (interpolation = "vertex")
        matrix4d[] primvars:basis = [((1, 2, 3, 4), (5, 6, 7, 8), (9, 10, 11, 12), (13, 14, 15, 16))] (interpolation = "vertex")
        int[] primvars:basis:indices = [0, 0, 0, 0]
        uniform token subsetFamily:materialBind:familyType = "nonOverlapping"
        def GeomSubset "BlueFaces" (prepend apiSchemas = ["MaterialBindingAPI"])
        {
            uniform token elementType = "face"
            uniform token familyName = "materialBind"
            int[] indices = [1]
            rel material:binding = </Looks/Blue>
        }
    }
    def Points "Cloud"
    {
        matrix4d xformOp:transform = ((1, 0, 0, 0), (0, 1, 0, 0), (0, 0, 1, 0), (10, 30, 50, 1))
        uniform token[] xformOpOrder = ["!resetXformStack!", "xformOp:transform"]
        point3f[] points = [(1, 2, 3), (5, 8, 13)]
        float[] widths = [2.5] (interpolation = "constant")
    }
    def BasisCurves "Line"
    {
        uniform token type = "linear"
        uniform token wrap = "periodic"
        int[] curveVertexCounts = [3]
        point3f[] points = [(0, 0, 0), (100, 0, 0), (100, 200, 0)]
        float[] widths = [3, 5, 7] (interpolation = "vertex")
    }
}
"#;

fn unavailable(name: &str) -> Result<Vec<u8>, String> {
    Err(format!("unexpected resource {name}"))
}

/// `wm.usd_import` with its defaults on an in-memory stage.
fn import_bytes(
    engine: &mut NativeEngine,
    source: &[u8],
    origin: &str,
    load: &impl Fn(&str) -> Result<Vec<u8>, String>,
) -> Imported {
    let options = ImportOptions::from_params(&json!({})).unwrap();
    import_stage(engine, source.to_vec(), Path::new(origin), load, &options).unwrap()
}

fn world(engine: &NativeEngine, object: Handle) -> Mat4 {
    let value = engine.get_json(object, "matrix_world").unwrap();
    Mat4::from_cols_array(&serde_json::from_value::<[f32; 16]>(value).unwrap())
}

fn data(engine: &NativeEngine, object: Handle) -> Handle {
    engine.ptr(object, "data").unwrap().unwrap()
}

#[test]
fn parity_usd_hierarchy_pivots_units_and_indexed_primvars() {
    let mut engine = factory();
    import_bytes(&mut engine, FIXTURE.as_bytes(), "parity.usda", &unavailable);
    engine.depsgraph_update().unwrap();
    let panel = engine.find(Kind::Object, "Panel").unwrap();
    let parent = engine.ptr(panel, "parent").unwrap().unwrap();
    assert_eq!(engine.value(parent).unwrap().id_name(), "Parent");
    // T(1,2,3) Rz(90) S(2,3,4) [T(.2,0,0) Rz(90) T(-.2,0,0)] * (1,0,0), then Y-up to Z-up.
    let p = world(&engine, panel).transform_point3(Vec3::X * 100.);
    assert!(p.abs_diff_eq(Vec3::new(-1.4, -3., 2.4), 1e-5), "{p:?}");
    let mesh = engine.mesh_read_columns(data(&engine, panel)).unwrap();
    let st = mesh.uv_maps.iter().find(|layer| layer.name == "st").unwrap();
    assert_eq!(*st.values, [[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]);
    assert!(mesh.normals.iter().all(|n| Vec3::from_array(*n).abs_diff_eq(Vec3::Z, 1e-6)));
    let color = mesh.colors.iter().find(|layer| layer.name == "displayColor").unwrap();
    assert_eq!(color.values[4], [0., 0., 1., 1.]);
    let floats = |name: &str| {
        engine
            .foreach_get_floats(data(&engine, panel), &format!("attributes.{name}"), "value", 1)
            .unwrap()
    };
    assert_eq!(floats("displayOpacity"), [0.5, 1., 0.5, 1.]);
    assert_eq!(floats("weight"), [1., 2., 3., 4.]);
    let matrix = [1., 5., 9., 13., 2., 6., 10., 14., 3., 7., 11., 15., 4., 8., 12., 16.];
    let matrices = engine
        .foreach_get_floats(data(&engine, panel), "attributes.basis", "value", 16)
        .unwrap();
    assert_eq!(matrices, matrix.repeat(4));
    // As Blender does: only the subset's material becomes a slot.
    let slots = engine.material_slots(data(&engine, panel)).unwrap();
    assert_eq!(
        slots.iter().map(|slot| engine.value(slot.unwrap()).unwrap().id_name().to_owned()).collect::<Vec<_>>(),
        ["Blue"]
    );
    assert_eq!(mesh.material_indices, [0, 0]);
    // Blender parents a `!resetXformStack!` prim like any other.
    let cloud = engine.find(Kind::Object, "Cloud").unwrap();
    assert!(world(&engine, cloud).w_axis.truncate().abs_diff_eq(Vec3::new(0.1, -5., 2.2), 1e-5));
    assert!(engine.find(Kind::PointCloud, "Cloud").is_ok());
    let line = engine.find(Kind::Curves, "Line").unwrap();
    let cyclic = engine
        .value(line)
        .unwrap()
        .array("geometry.attribute_storage.dna_attributes")
        .find(|attribute| attribute.string("name") == "cyclic")
        .and_then(|attribute| attribute.get(attribute.ptr("data")))
        .and_then(|array| array.data("data").and_then(|bytes| bytes.first().copied()));
    assert_eq!(cyclic, Some(1));
}

fn factory() -> NativeEngine {
    let bytes = ResetSpec { factory: true, ..Default::default() }.encode().unwrap();
    NativeEngine::from_bytes(&bytes).unwrap()
}

fn command(
    engine: &mut NativeEngine,
    run: fn(&mut NativeContext<'_>, &serde_json::Value) -> Result<serde_json::Value, CommandError>,
    params: serde_json::Value,
) {
    let mut files = DirectFiles;
    let mut ctx = NativeContext { engine, files: &mut files };
    run(&mut ctx, &params).unwrap();
}

#[test]
fn parity_usd_roundtrip_usda_crate_and_aligned_package() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = directory.path().join("fixture.usda");
    std::fs::write(&fixture, FIXTURE).unwrap();
    let mut engine = factory();
    command(&mut engine, import::asset_import, json!({"path": fixture}));
    let objects = ["Parent", "Panel"];
    let selection = Selection {
        objects: objects.map(str::to_owned).to_vec(),
        selected_only: false,
        apply_modifiers: true,
    };
    let (model, _) = scene::collect(&engine, &selection).unwrap();
    for (ext, magic) in [
        ("usda", b"#usda".as_slice()),
        ("usd", b"PXR-USDC"),
        ("usdc", b"PXR-USDC"),
        ("usdz", b"PK\x03\x04"),
    ] {
        let path = directory.path().join(format!("sample.{ext}"));
        command(&mut engine, export::asset_export, json!({"path": path, "objects": objects}));
        assert!(std::fs::read(&path).unwrap().starts_with(magic));
        let mut fresh = factory();
        command(&mut fresh, import::asset_import, json!({"path": path}));
        let (roundtrip, _) = scene::collect(&fresh, &selection).unwrap();
        let lhs = model.meshes.iter().find(|m| m.name == "Panel").unwrap();
        let rhs = roundtrip.meshes.iter().find(|m| m.name == "Panel").unwrap();
        assert_eq!(lhs.positions, rhs.positions, "{ext}");
        assert_eq!(lhs.corners, rhs.corners, "{ext}");
        assert!(lhs.matrix().abs_diff_eq(rhs.matrix(), 1e-5), "{ext}");
        assert_eq!(lhs.uvs, rhs.uvs, "{ext}");
        // As in Blender, `displayColor` is written without its alpha.
        let rgb = |mesh: &crate::native_assets_ops::model::Mesh| {
            mesh.colors[0].1.iter().map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>()
        };
        assert_eq!(rgb(lhs), rgb(rhs), "{ext}");
        let panel = fresh.find(Kind::Object, "Panel").unwrap();
        assert!(fresh.ptr(panel, "parent").unwrap().is_some(), "{ext}");
        let per_face = |model: &crate::native_assets_ops::model::Model,
                        mesh: &crate::native_assets_ops::model::Mesh| {
            mesh.face_slots
                .iter()
                .map(|&slot| model.materials[mesh.slots[slot as usize].unwrap()].base_color)
                .collect::<Vec<_>>()
        };
        assert_eq!(per_face(&model, lhs), per_face(&roundtrip, rhs), "{ext}");
    }
}

#[test]
fn parity_usd_composes_reference_payload_sublayer_and_selected_variant() {
    let main = br#"#usda 1.0
(
    upAxis = "Z"
    metersPerUnit = 1
    subLayers = [@./library/base.usda@]
)
def Xform "Ref" (prepend references = @./library/geometry.usda@</Geometry>) {}
def Xform "Payload" (prepend payload = @./library/geometry.usda@</Geometry>) {}
def Xform "Escape" (prepend references = @../outside.usda@</Geometry>) {}
"#;
    let geometry = br#"#usda 1.0
(
    defaultPrim = "Geometry"
)
def Xform "Geometry" (
    variants = { string detail = "triangle" }
    prepend variantSets = "detail"
)
{
    variantSet "detail" = {
        "triangle" {
            def Mesh "Selected"
            {
                uniform token subdivisionScheme = "none"
                point3f[] points = [(0, 0, 0), (1, 0, 0), (0, 2, 0)]
                int[] faceVertexCounts = [3]
                int[] faceVertexIndices = [0, 1, 2]
            }
        }
        "wrong" { def Mesh "Wrong" {} }
    }
}
"#;
    let base = b"#usda 1.0\ndef Xform \"Base\" {}\n";
    let mut engine = factory();
    let imported = import_bytes(&mut engine, main, "root.usda", &|path| match path {
        "library/base.usda" => Ok(base.to_vec()),
        "library/geometry.usda" => Ok(geometry.to_vec()),
        _ => panic!("unconfined or unexpected host read {path}"),
    });
    assert!(imported.objects.iter().any(|(name, ..)| name == "Base"));
    let mut meshes: Vec<&str> = imported
        .objects
        .iter()
        .filter(|(_, _, mesh)| *mesh)
        .map(|(name, ..)| name.as_str())
        .collect();
    meshes.sort_unstable();
    assert_eq!(meshes, ["Selected", "Selected.001"]);
    assert!(imported.warnings.iter().any(|w| w.contains("composition")));
}

/// One attribute of a composed stage, read at `time` or at its default.
fn authored(path: &Path, prim: &str, attribute: &str, time: Option<f64>) -> openusd::vt::Value {
    ba_blend::mesh::usd::with_stage(std::fs::read(path).unwrap(), path, &unavailable, |stage, _| {
        stage
            .prim(prim)
            .map_err(|e| e.to_string())?
            .attribute(attribute)
            .get_at::<openusd::vt::Value>(time.map(openusd::usd::TimeCode::new))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("{prim}.{attribute} is not authored"))
    })
    .unwrap()
}

#[test]
fn parity_usd_preview_texture_resolves_from_file_and_package() {
    use base64::Engine as _;
    use std::io::Read as _;
    let texture = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a764AAAAASUVORK5CYII=").unwrap();
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(source.join("checker.png"), &texture).unwrap();
    // Only the material of the face subset is bound, so it gets the texture.
    let textured = FIXTURE.replacen(
        "color3f inputs:diffuseColor = (0.125, 0.25, 0.75)\n            token outputs:surface\n        }",
        "color3f inputs:diffuseColor.connect = </Looks/Blue/Image.outputs:rgb>\n            token outputs:surface\n        }\n        def Shader \"Image\"\n        {\n            uniform token info:id = \"UsdUVTexture\"\n            asset inputs:file = @./checker.png@\n            float2 inputs:st.connect = </Looks/Blue/Reader.outputs:result>\n            float3 outputs:rgb\n        }\n        def Shader \"Reader\"\n        {\n            uniform token info:id = \"UsdPrimvarReader_float2\"\n            string inputs:varname = \"st\"\n            float2 outputs:result\n        }",
        1,
    );
    assert_ne!(textured, FIXTURE);
    std::fs::write(source.join("fixture.usda"), textured).unwrap();
    let mut engine = factory();
    command(&mut engine, import::asset_import, json!({"path": source.join("fixture.usda")}));
    for ext in ["usda", "usdc", "usdz"] {
        let out = directory.path().join(ext);
        std::fs::create_dir(&out).unwrap();
        let path = out.join(format!("textured.{ext}"));
        command(&mut engine, export::asset_export, json!({"path": path, "objects": ["Parent", "Panel"]}));
        let written = if ext == "usdz" {
            let mut package = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
            let mut bytes = Vec::new();
            package.by_name("textures/checker.png").unwrap().read_to_end(&mut bytes).unwrap();
            bytes
        } else {
            std::fs::read(out.join("textures/checker.png")).unwrap()
        };
        assert_eq!(written, texture, "{ext}");
        ba_blend::mesh::usd::with_stage(std::fs::read(&path).unwrap(), &path, &unavailable, |stage, _| {
            let material = stage.prim("/root/_materials/Blue").map_err(|e| e.to_string())?;
            let mut files = Vec::new();
            for shader in material.children().map_err(|e| e.to_string())? {
                let file = shader
                    .attribute("inputs:file")
                    .get_at::<openusd::vt::Value>(None::<openusd::usd::TimeCode>)
                    .map_err(|e| e.to_string())?;
                if let Some(openusd::vt::Value::AssetPath(file)) = file {
                    files.push(format!("{file:?}"));
                }
            }
            assert!(files.iter().any(|file| file.contains("textures/checker.png")), "{files:?}");
            Ok(())
        })
        .unwrap();
    }
}

#[test]
fn parity_usd_transform_times_are_local_and_serialized_in_crate() {
    let mut engine = factory();
    let root = engine.find(Kind::Object, "Cube").unwrap();
    let child = engine.find(Kind::Object, "Light").unwrap();
    engine.set_ptr(child, "parent", Some(root)).unwrap();
    engine.set_json(child, "location", json!([0., 2., 0.])).unwrap();
    for (frame, x) in [(1., 1.), (5., 5.)] {
        engine.set_json(root, "location", json!([x, 0., 0.])).unwrap();
        engine.keyframe_insert(root, "location", 0, Some(frame)).unwrap();
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("moves.usdc");
    command(
        &mut engine,
        export::asset_export,
        json!({"path": path, "objects": ["Cube", "Light"], "export_animations": true, "frame_start": 1, "frame_end": 5}),
    );
    let translation = |prim: &str, time: Option<f64>| match authored(&path, prim, "xformOp:translate", time) {
        openusd::vt::Value::Vec3d(v) => [v.x, v.y, v.z],
        other => panic!("{prim}: {other:?}"),
    };
    assert_eq!(translation("/root/Cube", Some(1.)), [1., 0., 0.]);
    assert_eq!(translation("/root/Cube", Some(5.)), [5., 0., 0.]);
    assert_eq!(translation("/root/Cube/Light", None)[1], 2.);
}

#[test]
fn parity_usd_blender_camera_and_light_fields_survive_native_authoring() {
    let source = br#"#usda 1.0
(
    upAxis = "Z"
    metersPerUnit = 1
)
def Xform "Stage"
{
    def Camera "View"
    {
        float focalLength = 0.5
        float horizontalAperture = 0.36
        float verticalAperture = 0.24
        float horizontalApertureOffset = 0.036
        float2 clippingRange = (0.25, 60)
    }
    def DiskLight "Pool" (prepend apiSchemas = ["ShapingAPI"])
    {
        float inputs:radius = 0.625
        float inputs:intensity = 16
        float inputs:exposure = 1
        bool inputs:normalize = true
        color3f inputs:color = (0.75, 0.625, 0.5)
        float inputs:shaping:cone:angle = 30
    }
    def DiskLight "Unshaped"
    {
        float inputs:radius = 0.575
    }
}
"#;
    let mut engine = factory();
    import_bytes(&mut engine, source, "optics.usda", &unavailable);
    let view = engine.find(Kind::Camera, "View").unwrap();
    let pool = engine.find(Kind::Light, "Pool").unwrap();
    let number = |handle, key| engine.get_json(handle, key).unwrap().as_f64().unwrap();
    assert!((number(view, "lens") - 50.).abs() < 1e-5);
    assert!((number(view, "shift_x") - 0.1).abs() < 1e-6);
    assert_eq!(number(view, "clip_start"), 0.25);
    assert_eq!(engine.get_json(pool, "shape").unwrap(), json!("DISK"));
    assert_eq!(number(pool, "size"), 1.25);
    assert_eq!(number(pool, "exposure"), 1.);
    // Blender reads no shaping cone into area lights.
    assert!((number(pool, "spread") - std::f64::consts::PI).abs() < 1e-6);
    assert!((number(pool, "energy") - 16. * std::f64::consts::PI).abs() < 1e-4);
    let unshaped = engine.find(Kind::Light, "Unshaped").unwrap();
    assert!((number(unshaped, "spread") - std::f64::consts::PI).abs() < 1e-6);
}

#[test]
fn parity_usd_blender_object_wrappers_keep_names_parenting_and_samples() {
    let source = br#"#usda 1.0
(
    upAxis = "Z"
    metersPerUnit = 1
    startTimeCode = 1
    endTimeCode = 9
)
def Xform "root" (customData = { dictionary Blender = { bool generated = true } })
{
    def Xform "USD_Root"
    {
        custom string userProperties:blender:object_name = "USD_Root"
        def Xform "USD_Panel"
        {
            custom string userProperties:blender:object_name = "USD_Panel"
            double3 xformOp:translate.timeSamples = { 1: (0.3, 0.4, 0.2), 9: (-0.2, 0.4, 0.2) }
            uniform token[] xformOpOrder = ["xformOp:translate"]
            def Mesh "USD_PanelMesh"
            {
                custom string userProperties:blender:data_name = "USD_PanelMesh"
                point3f[] points = [(-0.6,-0.4,0), (0.8,-0.55,0), (0.85,0.6,0)]
                int[] faceVertexCounts = [3]
                int[] faceVertexIndices = [0,1,2]
                uniform token subdivisionScheme = "none"
            }
        }
    }
}
"#;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("stock.usda");
    std::fs::write(&path, source).unwrap();
    let mut engine = factory();
    command(&mut engine, import::asset_import, json!({"path": path}));
    // Blender names a merged object after the mesh and skips the generated root.
    assert!(engine.find(Kind::Object, "root").is_err());
    assert!(engine.find(Kind::Object, "USD_Panel").is_err());
    let root = engine.find(Kind::Object, "USD_Root").unwrap();
    assert!(engine.ptr(root, "data").unwrap().is_none());
    let panel = engine.find(Kind::Object, "USD_PanelMesh").unwrap();
    assert_eq!(engine.ptr(panel, "parent").unwrap(), Some(root));
    assert_eq!(engine.value(data(&engine, panel)).unwrap().id_name(), "USD_PanelMesh");
    for (frame, x) in [(1, 0.3), (9, -0.2)] {
        engine.frame_set(frame).unwrap();
        engine.depsgraph_update().unwrap();
        let at = world(&engine, panel).w_axis.x;
        assert!((at - x).abs() < 1e-5, "frame {frame}: {at}");
    }
}

struct Broken(Vec<u8>);
impl FileHost for Broken {
    fn locate(&self, path: &Path) -> Result<PathBuf, CommandError> {
        Ok(path.to_owned())
    }
    fn source(&self, path: &Path) -> Result<PathBuf, CommandError> {
        self.locate(path)
    }
    fn read(&self, _: &Path) -> Result<Vec<u8>, CommandError> {
        Ok(self.0.clone())
    }
    fn destination(&self, _: &Path) -> Result<PathBuf, CommandError> {
        panic!("import tried to write a file")
    }
    fn publish(&mut self, _: Vec<Output>) -> Result<(), CommandError> {
        panic!("import tried to publish a file")
    }
}

#[test]
fn parity_usd_corrupt_crate_and_zip_do_not_edit_scene() {
    let bytes = ResetSpec {
        factory: true,
        ..Default::default()
    }
    .encode()
    .unwrap();
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    let before = engine.exact_save().to_vec();
    for (extension, signature) in [
        ("usdc", b"PXR-USDC\0\x08".as_slice()),
        ("usdz", b"PK\x03\x04\0\0"),
    ] {
        let mut files = Broken(signature.to_vec());
        let mut context = NativeContext {
            engine: &mut engine,
            files: &mut files,
        };
        let error = import::asset_import(
            &mut context,
            &json!({"path": format!("broken.{extension}")}),
        )
        .unwrap_err();
        assert!(error.message.contains("Cannot import"));
        assert_eq!(engine.exact_save(), before);
    }
}
