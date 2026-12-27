//! `Properties70` records and Blender's templates (`fbx_utils.py`).

use ufbx_write::tree::Elem;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum P {
    Bool,
    Integer,
    ULongLong,
    Double,
    Number,
    Enum,
    Vector3D,
    Vector,
    ColorRgb,
    Color,
    KString,
    Url,
    KTime,
    DateTime,
    Object,
    Compound,
    LclTranslation,
    LclRotation,
    LclScaling,
    Visibility,
    VisibilityInheritance,
    Roll,
    OpticalCenterX,
    OpticalCenterY,
    Fov,
    FovX,
    FovY,
}

impl P {
    fn labels(self) -> (&'static str, &'static str) {
        match self {
            P::Bool => ("bool", ""),
            P::Integer => ("int", "Integer"),
            P::ULongLong => ("ULongLong", ""),
            P::Double => ("double", "Number"),
            P::Number => ("Number", ""),
            P::Enum => ("enum", ""),
            P::Vector3D => ("Vector3D", "Vector"),
            P::Vector => ("Vector", ""),
            P::ColorRgb => ("ColorRGB", "Color"),
            P::Color => ("Color", ""),
            P::KString => ("KString", ""),
            P::Url => ("KString", "Url"),
            P::KTime => ("KTime", "Time"),
            P::DateTime => ("DateTime", ""),
            P::Object => ("object", ""),
            P::Compound => ("Compound", ""),
            P::LclTranslation => ("Lcl Translation", ""),
            P::LclRotation => ("Lcl Rotation", ""),
            P::LclScaling => ("Lcl Scaling", ""),
            P::Visibility => ("Visibility", ""),
            P::VisibilityInheritance => ("Visibility Inheritance", ""),
            P::Roll => ("Roll", ""),
            P::OpticalCenterX => ("OpticalCenterX", ""),
            P::OpticalCenterY => ("OpticalCenterY", ""),
            P::Fov => ("FieldOfView", ""),
            P::FovX => ("FieldOfViewX", ""),
            P::FovY => ("FieldOfViewY", ""),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum V {
    None,
    I(i64),
    D(f64),
    D3([f64; 3]),
    S(String),
}

impl PartialEq for V {
    fn eq(&self, other: &V) -> bool {
        match (self, other) {
            (V::None, V::None) => true,
            (V::I(a), V::I(b)) => a == b,
            (V::D(a), V::D(b)) => a == b,
            (V::I(a), V::D(b)) | (V::D(b), V::I(a)) => *a as f64 == *b,
            (V::D3(a), V::D3(b)) => a == b,
            (V::S(a), V::S(b)) => a == b,
            _ => false,
        }
    }
}

impl From<bool> for V {
    fn from(value: bool) -> V {
        V::I(value.into())
    }
}
impl From<i64> for V {
    fn from(value: i64) -> V {
        V::I(value)
    }
}
impl From<f64> for V {
    fn from(value: f64) -> V {
        V::D(value)
    }
}
impl From<[f64; 3]> for V {
    fn from(value: [f64; 3]) -> V {
        V::D3(value)
    }
}
impl From<&str> for V {
    fn from(value: &str) -> V {
        V::S(value.to_owned())
    }
}

fn flags(animatable: bool, animated: bool, custom: bool) -> &'static str {
    match (animatable, animated, custom) {
        (true, true, false) => "A+",
        (true, false, false) => "A",
        (false, _, false) => "",
        _ => "A+U",
    }
}

fn record(props: &mut Vec<Elem>, ptype: P, name: &str, value: &V, flags: &str) {
    let mut p = Elem::new("P");
    let (first, second) = ptype.labels();
    p.add_str(name).add_str(first).add_str(second).add_str(flags);
    match ptype {
        P::Object | P::Compound => {}
        P::Bool | P::Integer | P::Enum | P::VisibilityInheritance => {
            p.add_i32(match value {
                V::I(v) => *v as i32,
                V::D(v) => *v as i32,
                _ => 0,
            });
        }
        P::ULongLong | P::KTime => {
            p.add_i64(match value {
                V::I(v) => *v,
                V::D(v) => *v as i64,
                _ => 0,
            });
        }
        P::Double | P::Number | P::Visibility | P::Roll | P::OpticalCenterX | P::OpticalCenterY | P::Fov | P::FovX | P::FovY => {
            p.add_f64(match value {
                V::D(v) => *v,
                V::I(v) => *v as f64,
                _ => 0.0,
            });
        }
        P::Vector3D | P::Vector | P::ColorRgb | P::Color | P::LclTranslation | P::LclRotation | P::LclScaling => {
            if let V::D3(v) = value {
                for c in v {
                    p.add_f64(*c);
                }
            }
        }
        P::KString | P::Url | P::DateTime => {
            p.add_str(match value {
                V::S(v) => v.as_str(),
                _ => "",
            });
        }
    }
    props.push(p);
}

/// `elem_props_set`.
pub(super) fn set(props: &mut Vec<Elem>, ptype: P, name: &str, value: impl Into<V>) {
    record(props, ptype, name, &value.into(), "");
}

/// A user property, which always carries the `U` flag.
pub(super) fn custom(props: &mut Vec<Elem>, ptype: P, name: &str, value: impl Into<V>) {
    record(props, ptype, name, &value.into(), flags(false, false, true));
}

/// `elem_props_compound`: the compound record and its members' prefix.
pub(super) fn compound(props: &mut Vec<Elem>, name: &str) {
    record(props, P::Compound, name, &V::None, "");
}

pub(super) fn properties(items: Vec<Elem>) -> Elem {
    let mut elem = Elem::new("Properties70");
    elem.children = items;
    elem
}

pub(super) struct Entry {
    name: &'static str,
    value: V,
    ptype: P,
    animatable: bool,
}

pub(super) struct Template {
    key: &'static str,
    type_name: &'static str,
    prop_type_name: &'static str,
    entries: Vec<Entry>,
    pub users: usize,
    written: bool,
}

/// The templates of one file, in the order they were created.
#[derive(Default)]
pub(super) struct Templates(pub Vec<Template>);

impl Templates {
    pub fn add(&mut self, key: &'static str, users: usize, gscale: f64) {
        let (type_name, prop_type_name, entries) = definition(key, gscale);
        self.0.push(Template { key, type_name, prop_type_name, entries, users, written: false });
    }

    pub fn total_users(&self) -> usize {
        self.0.iter().map(|t| t.users).sum()
    }

    /// `elem_props_template_init` for one element.
    pub fn element(&self, key: &str) -> ElementProps<'_> {
        let template = self.0.iter().find(|t| t.key == key);
        let written = template.map(|t| vec![t.written; t.entries.len()]).unwrap_or_default();
        ElementProps { template, written, items: Vec::new() }
    }

    /// `fbx_templates_generate`: the `ObjectType` records of `Definitions`.
    pub fn generate(&mut self, definitions: &mut Elem) {
        let mut types: Vec<&'static str> = Vec::new();
        for template in &self.0 {
            if !types.contains(&template.type_name) {
                types.push(template.type_name);
            }
        }
        for type_name in types {
            let members: Vec<usize> = (0..self.0.len()).filter(|&i| self.0[i].type_name == type_name).collect();
            let users: usize = members.iter().map(|&i| self.0[i].users).sum();
            let object = definitions.child_str("ObjectType", type_name);
            object.child_i32("Count", users as i32);
            let mut chosen = members[0];
            let mut best = (0, 0);
            for (at, &i) in members.iter().enumerate() {
                let score = (self.0[i].users, self.0[i].entries.len());
                if at == 0 || score.0 > best.0 || score.0 == best.0 && score.1 > best.1 {
                    best = score;
                    chosen = i;
                }
            }
            self.0[chosen].written = true;
            // Blender writes the properties of the last subtype under the chosen one's name.
            let last = *members.last().expect("a template type has members");
            let name = self.0[chosen].prop_type_name;
            if !name.is_empty() && !self.0[last].entries.is_empty() {
                let template = object.child_str("PropertyTemplate", name);
                let mut items = Vec::with_capacity(self.0[last].entries.len());
                for entry in &self.0[last].entries {
                    record(&mut items, entry.ptype, entry.name, &entry.value, flags(entry.animatable, false, false));
                }
                template.children.push(properties(items));
            }
        }
    }
}

/// The property records of one element written against its template.
pub(super) struct ElementProps<'a> {
    template: Option<&'a Template>,
    written: Vec<bool>,
    pub items: Vec<Elem>,
}

impl ElementProps<'_> {
    pub fn set(&mut self, ptype: P, name: &str, value: impl Into<V>) {
        self.put(ptype, name, &value.into(), false, false);
    }

    /// `elem_props_template_set`: a value equal to a written template is left out.
    pub fn put(&mut self, ptype: P, name: &str, value: &V, animatable: bool, animated: bool) {
        let found = self.template.and_then(|t| t.entries.iter().position(|e| e.name == name));
        match (found, self.template) {
            (Some(i), Some(template)) if !animated => {
                let entry = &template.entries[i];
                if self.written[i] && entry.value == *value && entry.ptype == ptype {
                    return;
                }
                record(&mut self.items, ptype, name, value, flags(entry.animatable, false, false));
                self.written[i] = true;
            }
            _ => record(&mut self.items, ptype, name, value, flags(animatable, animated, false)),
        }
    }

    /// `elem_props_template_finalize`, then the records.
    pub fn finalize(mut self) -> Vec<Elem> {
        if let Some(template) = self.template {
            for (entry, written) in template.entries.iter().zip(&self.written) {
                if !written {
                    record(&mut self.items, entry.ptype, entry.name, &entry.value, flags(entry.animatable, false, false));
                }
            }
        }
        self.items
    }
}

fn entry(name: &'static str, value: impl Into<V>, ptype: P) -> Entry {
    Entry { name, value: value.into(), ptype, animatable: false }
}

fn animated(name: &'static str, value: impl Into<V>, ptype: P) -> Entry {
    Entry { name, value: value.into(), ptype, animatable: true }
}

const ZERO: [f64; 3] = [0.0; 3];
const ONE: [f64; 3] = [1.0; 3];

fn none(name: &'static str, ptype: P) -> Entry {
    Entry { name, value: V::None, ptype, animatable: false }
}

/// The `fbx_template_def_*` tables.
fn definition(key: &str, gscale: f64) -> (&'static str, &'static str, Vec<Entry>) {
    use P::*;
    match key {
        "GlobalSettings" => ("GlobalSettings", "", Vec::new()),
        "Null" => ("NodeAttribute", "FbxNull", vec![
            entry("Color", [0.8; 3], ColorRgb),
            entry("Size", 100.0, Double),
            entry("Look", 1i64, Enum),
        ]),
        "Light" => ("NodeAttribute", "FbxLight", vec![
            entry("LightType", 0i64, Enum),
            entry("CastLight", true, Bool),
            animated("Color", ONE, Color),
            animated("Intensity", 100.0, Number),
            animated("Exposure", 0.0, Number),
            entry("DecayType", 2i64, Enum),
            entry("DecayStart", 30.0 * gscale, Double),
            entry("CastShadows", true, Bool),
            animated("ShadowColor", ZERO, Color),
            entry("AreaLightShape", 0i64, Enum),
        ]),
        "Camera" => ("NodeAttribute", "FbxCamera", camera()),
        "Bone" => ("NodeAttribute", "LimbNode", Vec::new()),
        "Geometry" => ("Geometry", "FbxMesh", vec![
            entry("Color", [0.8; 3], ColorRgb),
            entry("BBoxMin", ZERO, Vector3D),
            entry("BBoxMax", ZERO, Vector3D),
            entry("Primary Visibility", true, Bool),
            entry("Casts Shadows", true, Bool),
            entry("Receive Shadows", true, Bool),
        ]),
        "Model" => ("Model", "FbxNode", model()),
        "BindPose" => ("Pose", "", Vec::new()),
        "Deformers" => ("Deformer", "", Vec::new()),
        "Material" => ("Material", "FbxSurfacePhong", vec![
            entry("ShadingModel", "Phong", KString),
            entry("MultiLayer", false, Bool),
            animated("EmissiveColor", ZERO, Color),
            animated("EmissiveFactor", 1.0, Number),
            animated("AmbientColor", [0.2; 3], Color),
            animated("AmbientFactor", 1.0, Number),
            animated("DiffuseColor", [0.8; 3], Color),
            animated("DiffuseFactor", 1.0, Number),
            animated("TransparentColor", ZERO, Color),
            animated("TransparencyFactor", 0.0, Number),
            animated("Opacity", 1.0, Number),
            entry("NormalMap", ZERO, Vector3D),
            entry("Bump", ZERO, Vector3D),
            entry("BumpFactor", 1.0, Double),
            entry("DisplacementColor", ZERO, ColorRgb),
            entry("DisplacementFactor", 1.0, Double),
            entry("VectorDisplacementColor", ZERO, ColorRgb),
            entry("VectorDisplacementFactor", 1.0, Double),
            animated("SpecularColor", [0.2; 3], Color),
            animated("SpecularFactor", 1.0, Number),
            animated("Shininess", 20.0, Number),
            animated("ShininessExponent", 20.0, Number),
            animated("ReflectionColor", ZERO, Color),
            animated("ReflectionFactor", 1.0, Number),
        ]),
        "TextureFile" => ("Texture", "FbxFileTexture", vec![
            entry("TextureTypeUse", 0i64, Enum),
            entry("AlphaSource", 2i64, Enum),
            entry("Texture alpha", 1.0, Double),
            entry("PremultiplyAlpha", true, Bool),
            entry("CurrentTextureBlendMode", 1i64, Enum),
            entry("CurrentMappingType", 0i64, Enum),
            entry("UVSet", "default", KString),
            entry("WrapModeU", 0i64, Enum),
            entry("WrapModeV", 0i64, Enum),
            entry("UVSwap", false, Bool),
            entry("Translation", ZERO, Vector3D),
            entry("Rotation", ZERO, Vector3D),
            entry("Scaling", ONE, Vector3D),
            entry("TextureRotationPivot", ZERO, Vector3D),
            entry("TextureScalingPivot", ZERO, Vector3D),
            entry("UseMaterial", false, Bool),
            entry("UseMipMap", false, Bool),
        ]),
        "Video" => ("Video", "FbxVideo", vec![
            entry("Width", 0i64, Integer),
            entry("Height", 0i64, Integer),
            entry("Path", "", Url),
            entry("AccessMode", 0i64, Enum),
            entry("StartFrame", 0i64, Integer),
            entry("StopFrame", 0i64, Integer),
            entry("Offset", 0i64, KTime),
            entry("PlaySpeed", 0.0, Double),
            entry("FreeRunning", false, Bool),
            entry("Loop", false, Bool),
            entry("InterlaceMode", 0i64, Enum),
            entry("ImageSequence", false, Bool),
            entry("ImageSequenceOffset", 0i64, Integer),
            entry("FrameRate", 0.0, Double),
            entry("LastFrame", 0i64, Integer),
        ]),
        "AnimationStack" => ("AnimationStack", "FbxAnimStack", vec![
            entry("Description", "", KString),
            entry("LocalStart", 0i64, KTime),
            entry("LocalStop", 0i64, KTime),
            entry("ReferenceStart", 0i64, KTime),
            entry("ReferenceStop", 0i64, KTime),
        ]),
        "AnimationLayer" => ("AnimationLayer", "FbxAnimLayer", vec![
            animated("Weight", 100.0, Number),
            entry("Mute", false, Bool),
            entry("Solo", false, Bool),
            entry("Lock", false, Bool),
            entry("Color", [0.8; 3], ColorRgb),
            entry("BlendMode", 0i64, Enum),
            entry("RotationAccumulationMode", 0i64, Enum),
            entry("ScaleAccumulationMode", 0i64, Enum),
            entry("BlendModeBypass", 0i64, ULongLong),
        ]),
        "AnimationCurveNode" => ("AnimationCurveNode", "FbxAnimCurveNode", vec![none("d", Compound)]),
        "AnimationCurve" => ("AnimationCurve", "", Vec::new()),
        _ => unreachable!("unknown FBX template"),
    }
}

fn model() -> Vec<Entry> {
    use P::*;
    let mut out = vec![
        entry("QuaternionInterpolate", 0i64, Enum),
        entry("RotationOffset", ZERO, Vector3D),
        entry("RotationPivot", ZERO, Vector3D),
        entry("ScalingOffset", ZERO, Vector3D),
        entry("ScalingPivot", ZERO, Vector3D),
        entry("TranslationActive", false, Bool),
        entry("TranslationMin", ZERO, Vector3D),
        entry("TranslationMax", ZERO, Vector3D),
    ];
    for name in ["TranslationMinX", "TranslationMinY", "TranslationMinZ", "TranslationMaxX", "TranslationMaxY", "TranslationMaxZ"] {
        out.push(entry(name, false, Bool));
    }
    out.push(entry("RotationOrder", 0i64, Enum));
    out.push(entry("RotationSpaceForLimitOnly", false, Bool));
    for name in ["RotationStiffnessX", "RotationStiffnessY", "RotationStiffnessZ"] {
        out.push(entry(name, 0.0, Double));
    }
    out.push(entry("AxisLen", 10.0, Double));
    out.push(entry("PreRotation", ZERO, Vector3D));
    out.push(entry("PostRotation", ZERO, Vector3D));
    out.push(entry("RotationActive", false, Bool));
    out.push(entry("RotationMin", ZERO, Vector3D));
    out.push(entry("RotationMax", ZERO, Vector3D));
    for name in ["RotationMinX", "RotationMinY", "RotationMinZ", "RotationMaxX", "RotationMaxY", "RotationMaxZ"] {
        out.push(entry(name, false, Bool));
    }
    out.push(entry("InheritType", 0i64, Enum));
    out.push(entry("ScalingActive", false, Bool));
    out.push(entry("ScalingMin", ZERO, Vector3D));
    out.push(entry("ScalingMax", ONE, Vector3D));
    for name in ["ScalingMinX", "ScalingMinY", "ScalingMinZ", "ScalingMaxX", "ScalingMaxY", "ScalingMaxZ"] {
        out.push(entry(name, false, Bool));
    }
    out.push(entry("GeometricTranslation", ZERO, Vector3D));
    out.push(entry("GeometricRotation", ZERO, Vector3D));
    out.push(entry("GeometricScaling", ONE, Vector3D));
    for name in [
        "MinDampRangeX", "MinDampRangeY", "MinDampRangeZ", "MaxDampRangeX", "MaxDampRangeY", "MaxDampRangeZ",
        "MinDampStrengthX", "MinDampStrengthY", "MinDampStrengthZ", "MaxDampStrengthX", "MaxDampStrengthY",
        "MaxDampStrengthZ", "PreferedAngleX", "PreferedAngleY", "PreferedAngleZ",
    ] {
        out.push(entry(name, 0.0, Double));
    }
    out.push(none("LookAtProperty", Object));
    out.push(none("UpVectorProperty", Object));
    out.push(entry("Show", true, Bool));
    out.push(entry("NegativePercentShapeSupport", true, Bool));
    out.push(entry("DefaultAttributeIndex", -1i64, Integer));
    out.push(entry("Freeze", false, Bool));
    out.push(entry("LODBox", false, Bool));
    out.push(animated("Lcl Translation", ZERO, LclTranslation));
    out.push(animated("Lcl Rotation", ZERO, LclRotation));
    out.push(animated("Lcl Scaling", ONE, LclScaling));
    out.push(animated("Visibility", 1.0, Visibility));
    out.push(entry("Visibility Inheritance", 1i64, VisibilityInheritance));
    out
}

fn camera() -> Vec<Entry> {
    use P::*;
    vec![
        entry("Color", [0.8; 3], ColorRgb),
        animated("Position", [0.0, 0.0, -50.0], Vector),
        animated("UpVector", [0.0, 1.0, 0.0], Vector),
        animated("InterestPosition", ZERO, Vector),
        animated("Roll", 0.0, Roll),
        animated("OpticalCenterX", 0.0, OpticalCenterX),
        animated("OpticalCenterY", 0.0, OpticalCenterY),
        animated("BackgroundColor", [0.63; 3], Color),
        animated("TurnTable", 0.0, Number),
        entry("DisplayTurnTableIcon", false, Bool),
        entry("UseMotionBlur", false, Bool),
        entry("UseRealTimeMotionBlur", true, Bool),
        animated("Motion Blur Intensity", 1.0, Number),
        entry("AspectRatioMode", 0i64, Enum),
        entry("AspectWidth", 320.0, Double),
        entry("AspectHeight", 200.0, Double),
        entry("PixelAspectRatio", 1.0, Double),
        animated("FilmOffsetX", 0.0, Number),
        animated("FilmOffsetY", 0.0, Number),
        entry("FilmWidth", 0.816, Double),
        entry("FilmHeight", 0.612, Double),
        entry("FilmAspectRatio", 1.3333333333333333, Double),
        entry("FilmSqueezeRatio", 1.0, Double),
        entry("FilmFormatIndex", 0i64, Enum),
        animated("PreScale", 1.0, Number),
        animated("FilmTranslateX", 0.0, Number),
        animated("FilmTranslateY", 0.0, Number),
        animated("FilmRollPivotX", 0.0, Number),
        animated("FilmRollPivotY", 0.0, Number),
        animated("FilmRollValue", 0.0, Number),
        entry("FilmRollOrder", 0i64, Enum),
        entry("ApertureMode", 2i64, Enum),
        entry("GateFit", 0i64, Enum),
        animated("FieldOfView", 25.114999771118164, Fov),
        animated("FieldOfViewX", 40.0, FovX),
        animated("FieldOfViewY", 40.0, FovY),
        animated("FocalLength", 34.89327621672628, Number),
        entry("CameraFormat", 0i64, Enum),
        entry("UseFrameColor", false, Bool),
        entry("FrameColor", [0.3; 3], ColorRgb),
        entry("ShowName", true, Bool),
        entry("ShowInfoOnMoving", true, Bool),
        entry("ShowGrid", true, Bool),
        entry("ShowOpticalCenter", false, Bool),
        entry("ShowAzimut", true, Bool),
        entry("ShowTimeCode", false, Bool),
        entry("ShowAudio", false, Bool),
        entry("AudioColor", [0.0, 1.0, 0.0], Vector3D),
        entry("NearPlane", 10.0, Double),
        entry("FarPlane", 4000.0, Double),
        entry("AutoComputeClipPanes", false, Bool),
        entry("ViewCameraToLookAt", true, Bool),
        entry("ViewFrustumNearFarPlane", false, Bool),
        entry("ViewFrustumBackPlaneMode", 2i64, Enum),
        animated("BackPlaneDistance", 4000.0, Number),
        entry("BackPlaneDistanceMode", 1i64, Enum),
        entry("ViewFrustumFrontPlaneMode", 2i64, Enum),
        animated("FrontPlaneDistance", 10.0, Number),
        entry("FrontPlaneDistanceMode", 1i64, Enum),
        entry("LockMode", false, Bool),
        entry("LockInterestNavigation", false, Bool),
        entry("FitImage", false, Bool),
        entry("Crop", false, Bool),
        entry("Center", true, Bool),
        entry("KeepRatio", true, Bool),
        entry("BackgroundAlphaTreshold", 0.5, Double),
        entry("ShowBackplate", true, Bool),
        animated("BackPlaneOffsetX", 0.0, Number),
        animated("BackPlaneOffsetY", 0.0, Number),
        animated("BackPlaneRotation", 0.0, Number),
        animated("BackPlaneScaleX", 1.0, Number),
        animated("BackPlaneScaleY", 1.0, Number),
        none("Background Texture", Object),
        entry("FrontPlateFitImage", true, Bool),
        entry("FrontPlateCrop", false, Bool),
        entry("FrontPlateCenter", true, Bool),
        entry("FrontPlateKeepRatio", true, Bool),
        entry("Foreground Opacity", 1.0, Double),
        entry("ShowFrontplate", true, Bool),
        animated("FrontPlaneOffsetX", 0.0, Number),
        animated("FrontPlaneOffsetY", 0.0, Number),
        animated("FrontPlaneRotation", 0.0, Number),
        animated("FrontPlaneScaleX", 1.0, Number),
        animated("FrontPlaneScaleY", 1.0, Number),
        none("Foreground Texture", Object),
        entry("DisplaySafeArea", false, Bool),
        entry("DisplaySafeAreaOnRender", false, Bool),
        entry("SafeAreaDisplayStyle", 1i64, Enum),
        entry("SafeAreaAspectRatio", 1.3333333333333333, Double),
        entry("Use2DMagnifierZoom", false, Bool),
        animated("2D Magnifier Zoom", 100.0, Number),
        animated("2D Magnifier X", 50.0, Number),
        animated("2D Magnifier Y", 50.0, Number),
        entry("CameraProjectionType", 0i64, Enum),
        entry("OrthoZoom", 1.0, Double),
        entry("UseRealTimeDOFAndAA", false, Bool),
        entry("UseDepthOfField", false, Bool),
        entry("FocusSource", 0i64, Enum),
        entry("FocusAngle", 3.5, Double),
        entry("FocusDistance", 200.0, Double),
        entry("UseAntialiasing", false, Bool),
        entry("AntialiasingIntensity", 0.77777, Double),
        entry("AntialiasingMethod", 0i64, Enum),
        entry("UseAccumulationBuffer", false, Bool),
        entry("FrameSamplingCount", 7i64, Integer),
        entry("FrameSamplingType", 1i64, Enum),
    ]
}
