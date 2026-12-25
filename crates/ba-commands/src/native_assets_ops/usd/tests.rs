use super::{Geometry, read, write};
use crate::native_assets_ops::{
    NativeContext,
    files::{FileHost, Output},
    import,
    model::Target,
    scene::{self, BuildOptions},
};
use ba_core::dom::{Kind, NativeEngine, ResetSpec};
use ba_protocol::CommandError;
use glam::{Mat4, Vec3};
use serde_json::json;
use std::{io::Cursor, path::{Path, PathBuf}};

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

#[test]
fn parity_usd_hierarchy_pivots_units_and_indexed_primvars() {
    let model = read(
        FIXTURE.as_bytes().to_vec(),
        "parity.usda",
        &unavailable,
        24.,
    )
    .unwrap();
    let panel = model.meshes.iter().find(|m| m.name == "Panel").unwrap();
    let p = panel.matrix().transform_point3(Vec3::X);
    // T(1,2,3) Rz(90) S(2,3,4) [T(.2,0,0) Rz(90) T(-.2,0,0)] * (1,0,0), then Y-up to Z-up.
    assert!(p.abs_diff_eq(Vec3::new(-1.4, -3., 2.4), 1e-6), "{p:?}");
    assert_eq!(
        panel.uvs,
        [[0., 0.], [1., 0.], [1., 1.], [0., 0.], [1., 1.], [0., 1.]]
    );
    assert_eq!(panel.normals, [[0., 0., 1.]; 6]);
    assert_eq!(panel.colors[0].1[4], [0., 0., 1., 0.5]);
    assert_eq!(panel.custom_attrs[0].2, [1., 2., 3., 1., 3., 4.]);
    assert_eq!(
        panel
            .slots
            .iter()
            .map(|s| &model.materials[s.unwrap()].name)
            .collect::<Vec<_>>(),
        ["Red", "Blue"]
    );
    assert_eq!(panel.face_slots, [0, 1]);
    let cloud = model.meshes.iter().find(|m| m.name == "Cloud").unwrap();
    assert!(
        cloud
            .matrix()
            .w_axis
            .truncate()
            .abs_diff_eq(Vec3::new(0.1, -0.5, 0.3), 1e-6)
    );
    assert!(
        model.usd.nodes.iter().any(
            |n| n.name == "Line" && matches!(n.geometry, Geometry::Curves { cyclic: true, .. })
        )
    );

    let bytes = ResetSpec {
        factory: true,
        ..Default::default()
    }
    .encode()
    .unwrap();
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    scene::build(
        &mut engine,
        &model,
        &BuildOptions {
            merge_vertices: false,
            merge_material_slots: true,
        },
    )
    .unwrap();
    engine.depsgraph_update().unwrap();
    let panel = engine.find(Kind::Object, "Panel").unwrap();
    let parent = engine.ptr(panel, "parent").unwrap().unwrap();
    assert_eq!(engine.value(parent).unwrap().id_name(), "Parent");
    let value = engine.get_json(panel, "matrix_world").unwrap();
    let cols: [f32; 16] = serde_json::from_value(value).unwrap();
    assert!(
        Mat4::from_cols_array(&cols)
            .transform_point3(Vec3::X)
            .abs_diff_eq(p, 1e-5)
    );
    assert!(engine.find(Kind::PointCloud, "Cloud").is_ok());
    assert!(engine.find(Kind::Curves, "Line").is_ok());
}

#[test]
fn parity_usd_roundtrip_usda_crate_and_aligned_package() {
    let model = read(
        FIXTURE.as_bytes().to_vec(),
        "fixture.usda",
        &unavailable,
        24.,
    )
    .unwrap();
    for (ext, magic) in [
        ("usda", b"#usda".as_slice()),
        ("usd", b"PXR-USDC"),
        ("usdc", b"PXR-USDC"),
        ("usdz", b"PK\x03\x04"),
    ] {
        let mut file = Cursor::new(Vec::new());
        write(&model, ext, "sample", &mut file).unwrap();
        let stage = file.into_inner();
        assert!(stage.starts_with(magic));
        let roundtrip = read(stage, format!("sample.{ext}"), &unavailable, 24.).unwrap();
        let panel = |model: &crate::native_assets_ops::model::Model| {
            model.meshes.iter().position(|m| m.name == "Panel").unwrap()
        };
        let lhs = &model.meshes[panel(&model)];
        let rhs = &roundtrip.meshes[panel(&roundtrip)];
        assert_eq!(lhs.positions, rhs.positions, "{ext}");
        assert_eq!(lhs.corners, rhs.corners, "{ext}");
        assert!(lhs.matrix().abs_diff_eq(rhs.matrix(), 1e-6), "{ext}");
        assert_eq!(lhs.uvs, rhs.uvs, "{ext}");
        assert_eq!(lhs.colors, rhs.colors, "{ext}");
        assert_eq!(lhs.face_slots, rhs.face_slots, "{ext}");
        assert!(roundtrip.usd.nodes.iter().any(|n| n.name == "Panel"
            && n.target == Some(Target::Mesh(panel(&roundtrip)))
            && n.parent.is_some()));
        for (left, right) in lhs.slots.iter().zip(&rhs.slots) {
            assert_eq!(
                model.materials[left.unwrap()].base_color,
                roundtrip.materials[right.unwrap()].base_color,
                "{ext}"
            );
        }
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
    let model = read(
        main.to_vec(),
        "root.usda",
        &|path| match path {
            "library/base.usda" => Ok(base.to_vec()),
            "library/geometry.usda" => Ok(geometry.to_vec()),
            _ => panic!("unconfined or unexpected host read {path}"),
        },
        24.,
    )
    .unwrap();
    assert!(model.usd.nodes.iter().any(|n| n.name == "Base"));
    assert_eq!(
        model
            .meshes
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>(),
        ["Selected", "Selected"]
    );
    assert!(model.warnings.iter().any(|w| w.contains("composition")));
}

#[test]
fn parity_usd_preview_texture_resolves_from_file_and_package() {
    use base64::Engine as _;
    let texture = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a764AAAAASUVORK5CYII=").unwrap();
    let mut model = read(
        FIXTURE.as_bytes().to_vec(),
        "fixture.usda",
        &unavailable,
        24.,
    )
    .unwrap();
    model
        .textures
        .push(crate::native_assets_ops::model::Texture {
            name: "checker.png".into(),
            bytes: texture.clone(),
        });
    let red = model
        .materials
        .iter_mut()
        .find(|m| m.name == "Red")
        .unwrap();
    red.texture = Some(0);
    red.uv_names.insert("base_color".into(), "UVMap".into());
    for ext in ["usda", "usdc", "usdz"] {
        let mut file = Cursor::new(Vec::new());
        let textures = write(&model, ext, "textured", &mut file).unwrap();
        let parsed = read(
            file.into_inner(),
            format!("textured.{ext}"),
            &|path| {
                let (_, bytes) = textures
                    .iter()
                    .find(|(resource, _)| resource == path)
                    .unwrap_or_else(|| panic!("{ext}: unexpected external read {path}"));
                Ok(bytes.clone())
            },
            24.,
        )
        .unwrap();
        let mat = parsed.materials.iter().find(|m| m.name == "Red").unwrap();
        assert_eq!(
            mat.uv_names.get("base_color").map(String::as_str),
            Some("UVMap"),
            "{ext}: {:?}",
            parsed.warnings
        );
        assert_eq!(
            parsed.textures[mat.texture.unwrap()].bytes,
            texture,
            "{ext}"
        );
    }
}

#[test]
fn parity_usd_transform_times_are_local_and_serialized_in_crate() {
    let src = br#"#usda 1.0
(
    upAxis = "Z"
    metersPerUnit = 1
    startTimeCode = 1
    endTimeCode = 5
    timeCodesPerSecond = 24
)
def Xform "Root"
{
    double3 xformOp:translate.timeSamples = { 1: (1, 0, 0), 5: (5, 0, 0) }
    uniform token[] xformOpOrder = ["xformOp:translate"]
    def Xform "Child"
    {
        double3 xformOp:translate = (0, 2, 0)
        uniform token[] xformOpOrder = ["xformOp:translate"]
    }
}
"#;
    let mut model = read(src.to_vec(), "moves.usda", &unavailable, 24.).unwrap();
    assert_eq!(
        model.usd.nodes[0]
            .samples
            .iter()
            .map(|(frame, matrix)| (*frame, matrix.w_axis.x))
            .collect::<Vec<_>>(),
        [(1., 1.), (5., 5.)]
    );
    assert!(model.usd.nodes[1].samples.is_empty());
    model.usd.fps = Some(24.);
    model.usd.range = Some((1, 5));
    let mut file = Cursor::new(Vec::new());
    write(&model, "usdc", "moves", &mut file).unwrap();
    let roundtrip = read(file.into_inner(), "moves.usdc", &unavailable, 24.).unwrap();
    let root = roundtrip
        .usd
        .nodes
        .iter()
        .find(|node| node.name == "Root")
        .unwrap();
    let child = roundtrip
        .usd
        .nodes
        .iter()
        .find(|node| node.name == "Child")
        .unwrap();
    assert_eq!(root.samples, model.usd.nodes[0].samples);
    assert_eq!(child.local.w_axis.y, 2.);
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
    let model = read(source.to_vec(), "optics.usda", &unavailable, 24.).unwrap();
    let bytes = ResetSpec {
        factory: true,
        ..Default::default()
    }
    .encode()
    .unwrap();
    let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
    scene::build(
        &mut engine,
        &model,
        &BuildOptions {
            merge_vertices: false,
            merge_material_slots: true,
        },
    )
    .unwrap();
    let view = engine.find(Kind::Camera, "View").unwrap();
    let pool = engine.find(Kind::Light, "Pool").unwrap();
    let number = |handle, key| engine.get_json(handle, key).unwrap().as_f64().unwrap();
    assert!((number(view, "lens") - 50.).abs() < 1e-5);
    assert!((number(view, "shift_x") - 0.1).abs() < 1e-6);
    assert_eq!(number(view, "clip_start"), 0.25);
    assert_eq!(engine.get_json(pool, "shape").unwrap(), json!("DISK"));
    assert_eq!(number(pool, "size"), 1.25);
    assert_eq!(number(pool, "exposure"), 1.);
    assert!((number(pool, "spread") - std::f64::consts::FRAC_PI_3).abs() < 1e-6);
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
    let model = read(source.to_vec(), "stock.usda", &unavailable, 24.).unwrap();
    assert_eq!(model.usd.nodes.len(), 2);
    let root = &model.usd.nodes[0];
    assert_eq!(root.name, "USD_Root");
    assert_eq!(root.parent, None);
    let panel = &model.usd.nodes[1];
    assert_eq!(panel.name, "USD_Panel");
    assert_eq!(panel.parent, Some(0));
    assert_eq!(panel.target, Some(Target::Mesh(0)));
    assert_eq!(model.meshes[0].name, "USD_Panel");
    assert_eq!(
        panel
            .samples
            .iter()
            .map(|(frame, value)| (*frame, value.w_axis.x))
            .collect::<Vec<_>>(),
        [(1., 0.3), (9., -0.2)]
    );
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
