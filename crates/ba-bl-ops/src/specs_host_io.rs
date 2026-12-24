//! The seven stock operator endpoints whose bodies run in the host: the FBX and glTF
//! exchange add-ons and the Cycles add-on's three operators.
//!
//! Transcribed from bpy.ops.<category>.<name>.get_rna_type() on stock Blender 5.3.0 with
//! its bundled add-ons enabled (io_scene_fbx 5.15.0, io_scene_gltf2, cycles): label,
//! description, bl_options, and every declared property with its type, subtype, array
//! length, default, range, enum items, hidden and required flags. A property Blender
//! registers is here with the value Blender reports; nothing is guessed.
//!
//! Their bodies are not JavaScript: the exchange formats read and write files and Blender
//! data through ba-commands (FBX, glTF, Cycles denoise/merge), so OpDispatch::Host marks
//! the ids and bpy.ops reaches the host dispatcher for them, while schema.search and
//! schema.describe still see the full stock schema.

use crate::{ContextRequirement, EnumItem, OpDispatch, OpSpec, PropDefault, PropKind, PropSpec};

/// A boolean property with Blender's label and description.
macro_rules! bool_prop {
    ($name:expr, $label:expr, $description:expr, $default:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: $description,
            kind: PropKind::Bool,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Bool($default),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: &[],
            is_hidden: false,
            is_required: false,
            options: &[],
        }
    };
}

/// An integer property with its hard and soft range.
macro_rules! int_prop {
    ($name:expr, $label:expr, $description:expr, $default:expr, $min:expr, $max:expr, $soft_min:expr, $soft_max:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: $description,
            kind: PropKind::Int,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Int($default),
            min: $min,
            max: $max,
            soft_min: $soft_min,
            soft_max: $soft_max,
            items: &[],
            is_hidden: false,
            is_required: false,
            options: &[],
        }
    };
}

/// A float property with its hard and soft range.
macro_rules! float_prop {
    ($name:expr, $label:expr, $description:expr, $default:expr, $min:expr, $max:expr, $soft_min:expr, $soft_max:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: $description,
            kind: PropKind::Float,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Float($default),
            min: $min,
            max: $max,
            soft_min: $soft_min,
            soft_max: $soft_max,
            items: &[],
            is_hidden: false,
            is_required: false,
            options: &[],
        }
    };
}

/// A string property with Blender's subtype and default.
macro_rules! str_prop {
    ($name:expr, $label:expr, $description:expr, $subtype:expr, $default:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: $description,
            kind: PropKind::String,
            subtype: $subtype,
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Str($default),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: &[],
            is_hidden: false,
            is_required: false,
            options: &[],
        }
    };
}

/// A single-choice enum property and its items.
macro_rules! enum_prop {
    ($name:expr, $label:expr, $description:expr, $default:expr, $items:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: $description,
            kind: PropKind::Enum,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Str($default),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: $items,
            is_hidden: false,
            is_required: false,
            options: &[],
        }
    };
}

/// A multi-choice (flag) enum property, its default set and its items.
macro_rules! flag_prop {
    ($name:expr, $label:expr, $description:expr, $default:expr, $items:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: $description,
            kind: PropKind::Enum,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: true,
            default: PropDefault::Flags($default),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: $items,
            is_hidden: false,
            is_required: false,
            options: &[],
        }
    };
}

/// The UI-only file collection ImportHelper declares, which the host fills from filepath.
macro_rules! files_prop {
    ($name:expr, $label:expr) => {
        PropSpec {
            name: $name,
            label: $label,
            description: "",
            kind: PropKind::Collection,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Strs(&[]),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: &[],
            is_hidden: true,
            is_required: false,
            options: &[],
        }
    };
}

/// export_scene.fbx.apply_scale_options items: Apply Scalings.
static ITEMS_EXPORT_SCENE_FBX_APPLY_SCALE_OPTIONS: &[EnumItem] = &[
    EnumItem {
        id: "FBX_SCALE_NONE",
        label: "All Local",
        description: "Apply custom scaling and units scaling to each object transformation, FBX scale remains at 1.0",
    },
    EnumItem {
        id: "FBX_SCALE_UNITS",
        label: "FBX Units Scale",
        description: "Apply custom scaling to each object transformation, and units scaling to FBX scale",
    },
    EnumItem {
        id: "FBX_SCALE_CUSTOM",
        label: "FBX Custom Scale",
        description: "Apply custom scaling to FBX scale, and units scaling to each object transformation",
    },
    EnumItem {
        id: "FBX_SCALE_ALL",
        label: "FBX All",
        description: "Apply custom scaling and units scaling to FBX scale",
    },
];

/// export_scene.fbx.object_types items: Object Types.
static ITEMS_EXPORT_SCENE_FBX_OBJECT_TYPES: &[EnumItem] = &[
    EnumItem {
        id: "EMPTY",
        label: "Empty",
        description: "",
    },
    EnumItem {
        id: "CAMERA",
        label: "Camera",
        description: "",
    },
    EnumItem {
        id: "LIGHT",
        label: "Lamp",
        description: "",
    },
    EnumItem {
        id: "ARMATURE",
        label: "Armature",
        description: "WARNING: not supported in dupli/group instances",
    },
    EnumItem {
        id: "MESH",
        label: "Mesh",
        description: "",
    },
    EnumItem {
        id: "OTHER",
        label: "Other",
        description: "Other geometry types, like curve, meta-ball, etc. (converted to meshes)",
    },
];

/// export_scene.fbx.mesh_smooth_type items: Smoothing.
static ITEMS_EXPORT_SCENE_FBX_MESH_SMOOTH_TYPE: &[EnumItem] = &[
    EnumItem {
        id: "OFF",
        label: "Normals Only",
        description: "Export only normals instead of writing edge or face smoothing data",
    },
    EnumItem {
        id: "FACE",
        label: "Face",
        description: "Write face smoothing",
    },
    EnumItem {
        id: "EDGE",
        label: "Edge",
        description: "Write edge smoothing",
    },
    EnumItem {
        id: "SMOOTH_GROUP",
        label: "Smoothing Groups",
        description: "Write face smoothing groups",
    },
];

/// export_scene.fbx.colors_type items: Vertex Colors.
static ITEMS_EXPORT_SCENE_FBX_COLORS_TYPE: &[EnumItem] = &[
    EnumItem {
        id: "NONE",
        label: "None",
        description: "Do not export color attributes",
    },
    EnumItem {
        id: "SRGB",
        label: "sRGB",
        description: "Export colors in sRGB color space",
    },
    EnumItem {
        id: "LINEAR",
        label: "Linear",
        description: "Export colors in linear color space",
    },
];

/// export_scene.fbx.primary_bone_axis items: Primary Bone Axis.
static ITEMS_EXPORT_SCENE_FBX_PRIMARY_BONE_AXIS: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Axis",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Axis",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Axis",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Axis",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Axis",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Axis",
        description: "",
    },
];

/// export_scene.fbx.secondary_bone_axis items: Secondary Bone Axis.
static ITEMS_EXPORT_SCENE_FBX_SECONDARY_BONE_AXIS: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Axis",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Axis",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Axis",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Axis",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Axis",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Axis",
        description: "",
    },
];

/// export_scene.fbx.armature_nodetype items: Armature FBXNode Type.
static ITEMS_EXPORT_SCENE_FBX_ARMATURE_NODETYPE: &[EnumItem] = &[
    EnumItem {
        id: "NULL",
        label: "Null",
        description: "'Null' FBX node, similar to Blender's Empty (default)",
    },
    EnumItem {
        id: "ROOT",
        label: "Root",
        description: "'Root' FBX node, supposed to be the root of chains of bones...",
    },
    EnumItem {
        id: "LIMBNODE",
        label: "LimbNode",
        description: "'LimbNode' FBX node, a regular joint between two bones...",
    },
];

/// export_scene.fbx.path_mode items: Path Mode.
static ITEMS_EXPORT_SCENE_FBX_PATH_MODE: &[EnumItem] = &[
    EnumItem {
        id: "AUTO",
        label: "Auto",
        description: "Use relative paths with subdirectories only",
    },
    EnumItem {
        id: "ABSOLUTE",
        label: "Absolute",
        description: "Always write absolute paths",
    },
    EnumItem {
        id: "RELATIVE",
        label: "Relative",
        description: "Write relative paths where possible",
    },
    EnumItem {
        id: "MATCH",
        label: "Match",
        description: "Match absolute/relative setting with input path",
    },
    EnumItem {
        id: "STRIP",
        label: "Strip",
        description: "Filename only",
    },
    EnumItem {
        id: "COPY",
        label: "Copy",
        description: "Copy the file to the destination path (or subdirectory)",
    },
];

/// export_scene.fbx.batch_mode items: Batch Mode.
static ITEMS_EXPORT_SCENE_FBX_BATCH_MODE: &[EnumItem] = &[
    EnumItem {
        id: "OFF",
        label: "Off",
        description: "Active scene to file",
    },
    EnumItem {
        id: "SCENE",
        label: "Scene",
        description: "Each scene as a file",
    },
    EnumItem {
        id: "COLLECTION",
        label: "Collection",
        description: "Each collection (data-block ones) as a file, does not include content of children collections",
    },
    EnumItem {
        id: "SCENE_COLLECTION",
        label: "Scene Collections",
        description: "Each collection (including master, non-data-block ones) of each scene as a file, including content from children collections",
    },
    EnumItem {
        id: "ACTIVE_SCENE_COLLECTION",
        label: "Active Scene Collections",
        description: "Each collection (including master, non-data-block one) of the active scene as a file, including content from children collections",
    },
];

/// export_scene.fbx.axis_forward items: Forward.
static ITEMS_EXPORT_SCENE_FBX_AXIS_FORWARD: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Forward",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Forward",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Forward",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Forward",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Forward",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Forward",
        description: "",
    },
];

/// export_scene.fbx.axis_up items: Up.
static ITEMS_EXPORT_SCENE_FBX_AXIS_UP: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Up",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Up",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Up",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Up",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Up",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Up",
        description: "",
    },
];

/// export_scene.fbx (Export FBX), as stock registers it.
pub static EXPORT_SCENE_FBX: OpSpec = OpSpec {
    id: "export_scene.fbx",
    label: "Export FBX",
    description: "Write a FBX file. Baku's native writer applies filepath, use_selection, use_mesh_modifiers, bake_anim/use_anim, axis_forward '-Z', axis_up 'Y', apply_scale_options 'FBX_SCALE_NONE', global_scale 1 and always writes custom properties: every other property declared here is refused by name, not silently ignored (use_custom_props false, visibility filters, ...).",
    options: &["PRESET", "UNDO"],
    props: &[
        str_prop!(
            "filepath",
            "File Path",
            "Filepath used for exporting the file",
            "FILE_PATH",
            ""
        ),
        bool_prop!(
            "check_existing",
            "Check Existing",
            "Check and warn on overwriting existing files",
            true
        ),
        str_prop!("filter_glob", "filter_glob", "", "NONE", "*.fbx"),
        bool_prop!(
            "use_selection",
            "Selected Objects",
            "Export selected and visible objects only",
            false
        ),
        bool_prop!(
            "use_visible",
            "Visible Objects",
            "Export visible objects only",
            false
        ),
        bool_prop!(
            "use_active_collection",
            "Active Collection",
            "Export only objects from the active collection (and its children)",
            false
        ),
        str_prop!(
            "collection",
            "Source Collection",
            "Export only objects from this collection (and its children)",
            "NONE",
            ""
        ),
        float_prop!(
            "global_scale",
            "Scale",
            "Scale all data (Some importers do not support scaled armatures!)",
            1.0,
            Some(0.0010000000474974513),
            Some(1000.0),
            Some(0.009999999776482582),
            Some(1000.0)
        ),
        bool_prop!(
            "apply_unit_scale",
            "Apply Unit",
            "Take into account current Blender units settings (if unset, raw Blender Units values are used as-is)",
            true
        ),
        enum_prop!(
            "apply_scale_options",
            "Apply Scalings",
            "How to apply custom and units scalings in generated FBX file (Blender uses FBX scale to detect units on import, but many other applications do not handle the same way)",
            "FBX_SCALE_NONE",
            ITEMS_EXPORT_SCENE_FBX_APPLY_SCALE_OPTIONS
        ),
        bool_prop!(
            "use_space_transform",
            "Use Space Transform",
            "Apply global space transform to the object rotations. When disabled only the axis space is written to the file and all object transforms are left as-is",
            true
        ),
        bool_prop!(
            "bake_space_transform",
            "Apply Transform",
            "Bake space transform into object data, avoids getting unwanted rotations to objects when target space is not aligned with Blender's space (WARNING! experimental option, use at own risk, known to be broken with armatures/animations)",
            false
        ),
        flag_prop!(
            "object_types",
            "Object Types",
            "Which kind of object to export",
            &["LIGHT", "OTHER", "ARMATURE", "EMPTY", "MESH", "CAMERA"],
            ITEMS_EXPORT_SCENE_FBX_OBJECT_TYPES
        ),
        bool_prop!(
            "use_mesh_modifiers",
            "Apply Modifiers",
            "Apply modifiers to mesh objects (except Armature ones) - WARNING: prevents exporting shape keys",
            true
        ),
        bool_prop!(
            "use_mesh_modifiers_render",
            "Use Modifiers Render Setting",
            "Use render settings when applying modifiers to mesh objects (DISABLED in Blender 2.8)",
            true
        ),
        enum_prop!(
            "mesh_smooth_type",
            "Smoothing",
            "Export smoothing information (prefer 'Normals Only' option if your target importer understands custom normals)",
            "OFF",
            ITEMS_EXPORT_SCENE_FBX_MESH_SMOOTH_TYPE
        ),
        enum_prop!(
            "colors_type",
            "Vertex Colors",
            "Export vertex color attributes",
            "SRGB",
            ITEMS_EXPORT_SCENE_FBX_COLORS_TYPE
        ),
        bool_prop!(
            "prioritize_active_color",
            "Prioritize Active Color",
            "Make sure active color will be exported first. Could be important since some other software can discard other color attributes besides the first one",
            false
        ),
        bool_prop!(
            "use_subsurf",
            "Export Subdivision Surface",
            "Export the last Catmull-Rom subdivision modifier as FBX subdivision (does not apply the modifier even if 'Apply Modifiers' is enabled)",
            false
        ),
        bool_prop!(
            "use_mesh_edges",
            "Loose Edges",
            "Export loose edges (as two-vertices polygons)",
            false
        ),
        bool_prop!(
            "use_tspace",
            "Tangent Space",
            "Add binormal and tangent vectors, together with normal they form the tangent space (will only work correctly with tris/quads only meshes!)",
            false
        ),
        bool_prop!(
            "use_triangles",
            "Triangulate Faces",
            "Convert all faces to triangles",
            false
        ),
        bool_prop!(
            "use_custom_props",
            "Custom Properties",
            "Export custom properties",
            false
        ),
        bool_prop!(
            "add_leaf_bones",
            "Add Leaf Bones",
            "Append a final bone to the end of each chain to specify last bone length (use this when you intend to edit the armature from exported data)",
            true
        ),
        enum_prop!(
            "primary_bone_axis",
            "Primary Bone Axis",
            "",
            "Y",
            ITEMS_EXPORT_SCENE_FBX_PRIMARY_BONE_AXIS
        ),
        enum_prop!(
            "secondary_bone_axis",
            "Secondary Bone Axis",
            "",
            "X",
            ITEMS_EXPORT_SCENE_FBX_SECONDARY_BONE_AXIS
        ),
        bool_prop!(
            "use_armature_deform_only",
            "Only Deform Bones",
            "Only write deforming bones (and non-deforming ones when they have deforming children)",
            false
        ),
        enum_prop!(
            "armature_nodetype",
            "Armature FBXNode Type",
            "FBX type of node (object) used to represent Blender's armatures (use the Null type unless you experience issues with the other app, as other choices may not import back perfectly into Blender...)",
            "NULL",
            ITEMS_EXPORT_SCENE_FBX_ARMATURE_NODETYPE
        ),
        bool_prop!(
            "bake_anim",
            "Baked Animation",
            "Export baked keyframe animation",
            true
        ),
        bool_prop!(
            "bake_anim_use_all_bones",
            "Key All Bones",
            "Force exporting at least one key of animation for all bones (needed with some target applications, like UE4)",
            true
        ),
        bool_prop!(
            "bake_anim_use_nla_strips",
            "NLA Strips",
            "Export each non-muted NLA strip as a separated FBX's AnimStack, if any, instead of global scene animation",
            true
        ),
        bool_prop!(
            "bake_anim_use_all_actions",
            "All Actions",
            "Export each action as a separated FBX's AnimStack, instead of global scene animation (note that animated objects will get all actions compatible with them, others will get no animation at all)",
            true
        ),
        bool_prop!(
            "bake_anim_force_startend_keying",
            "Force Start/End Keying",
            "Always add a keyframe at start and end of actions for animated channels",
            true
        ),
        float_prop!(
            "bake_anim_step",
            "Sampling Rate",
            "How often to evaluate animated values (in frames)",
            1.0,
            Some(0.009999999776482582),
            Some(100.0),
            Some(0.10000000149011612),
            Some(10.0)
        ),
        float_prop!(
            "bake_anim_simplify_factor",
            "Simplify",
            "How much to simplify baked values (0.0 to disable, the higher the more simplified)",
            1.0,
            Some(0.0),
            Some(100.0),
            Some(0.0),
            Some(10.0)
        ),
        enum_prop!(
            "path_mode",
            "Path Mode",
            "Method used to reference paths",
            "AUTO",
            ITEMS_EXPORT_SCENE_FBX_PATH_MODE
        ),
        bool_prop!(
            "embed_textures",
            "Embed Textures",
            "Embed textures in FBX binary file (only for \"Copy\" path mode!)",
            false
        ),
        enum_prop!(
            "batch_mode",
            "Batch Mode",
            "",
            "OFF",
            ITEMS_EXPORT_SCENE_FBX_BATCH_MODE
        ),
        bool_prop!(
            "use_batch_own_dir",
            "Batch Own Dir",
            "Create a dir for each exported file",
            true
        ),
        bool_prop!("use_metadata", "Use Metadata", "", true),
        enum_prop!(
            "axis_forward",
            "Forward",
            "",
            "-Z",
            ITEMS_EXPORT_SCENE_FBX_AXIS_FORWARD
        ),
        enum_prop!("axis_up", "Up", "", "Y", ITEMS_EXPORT_SCENE_FBX_AXIS_UP),
    ],
    dispatch: OpDispatch::Host,
    requires_file_io: true,
    context_requirement: ContextRequirement::Always,
};

/// import_scene.fbx.ui_tab items: ui_tab.
static ITEMS_IMPORT_SCENE_FBX_UI_TAB: &[EnumItem] = &[
    EnumItem {
        id: "MAIN",
        label: "Main",
        description: "Main basic settings",
    },
    EnumItem {
        id: "ARMATURE",
        label: "Armatures",
        description: "Armature-related settings",
    },
];

/// import_scene.fbx.colors_type items: Vertex Colors.
static ITEMS_IMPORT_SCENE_FBX_COLORS_TYPE: &[EnumItem] = &[
    EnumItem {
        id: "NONE",
        label: "None",
        description: "Do not import color attributes",
    },
    EnumItem {
        id: "SRGB",
        label: "sRGB",
        description: "Expect file colors in sRGB color space",
    },
    EnumItem {
        id: "LINEAR",
        label: "Linear",
        description: "Expect file colors in linear color space",
    },
];

/// import_scene.fbx.primary_bone_axis items: Primary Bone Axis.
static ITEMS_IMPORT_SCENE_FBX_PRIMARY_BONE_AXIS: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Axis",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Axis",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Axis",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Axis",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Axis",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Axis",
        description: "",
    },
];

/// import_scene.fbx.secondary_bone_axis items: Secondary Bone Axis.
static ITEMS_IMPORT_SCENE_FBX_SECONDARY_BONE_AXIS: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Axis",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Axis",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Axis",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Axis",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Axis",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Axis",
        description: "",
    },
];

/// import_scene.fbx.mtl_name_collision_mode items: Material Name Collision.
static ITEMS_IMPORT_SCENE_FBX_MTL_NAME_COLLISION_MODE: &[EnumItem] = &[
    EnumItem {
        id: "MAKE_UNIQUE",
        label: "Make Unique",
        description: "Import each FBX material as a unique Blender material",
    },
    EnumItem {
        id: "REFERENCE_EXISTING",
        label: "Reference Existing",
        description: "If a material with the same name already exists, reference that instead of importing",
    },
];

/// import_scene.fbx.axis_forward items: Forward.
static ITEMS_IMPORT_SCENE_FBX_AXIS_FORWARD: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Forward",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Forward",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Forward",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Forward",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Forward",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Forward",
        description: "",
    },
];

/// import_scene.fbx.axis_up items: Up.
static ITEMS_IMPORT_SCENE_FBX_AXIS_UP: &[EnumItem] = &[
    EnumItem {
        id: "X",
        label: "X Up",
        description: "",
    },
    EnumItem {
        id: "Y",
        label: "Y Up",
        description: "",
    },
    EnumItem {
        id: "Z",
        label: "Z Up",
        description: "",
    },
    EnumItem {
        id: "-X",
        label: "-X Up",
        description: "",
    },
    EnumItem {
        id: "-Y",
        label: "-Y Up",
        description: "",
    },
    EnumItem {
        id: "-Z",
        label: "-Z Up",
        description: "",
    },
];

/// import_scene.fbx (Import FBX), as stock registers it.
pub static IMPORT_SCENE_FBX: OpSpec = OpSpec {
    id: "import_scene.fbx",
    label: "Import FBX",
    description: "Load an FBX file. Baku applies filepath, use_anim and anim_offset. The native importer reads the file's axes, units, bone transforms and animation takes; non-default unsupported options are refused by name.",
    options: &["PRESET", "UNDO"],
    props: &[
        str_prop!(
            "filepath",
            "File Path",
            "Filepath used for importing the file",
            "FILE_PATH",
            ""
        ),
        str_prop!("directory", "directory", "", "DIR_PATH", ""),
        str_prop!("filter_glob", "filter_glob", "", "NONE", "*.fbx"),
        files_prop!("files", "File Path"),
        enum_prop!(
            "ui_tab",
            "ui_tab",
            "Import options categories",
            "MAIN",
            ITEMS_IMPORT_SCENE_FBX_UI_TAB
        ),
        bool_prop!(
            "use_manual_orientation",
            "Manual Orientation",
            "Specify orientation and scale, instead of using embedded data in FBX file",
            false
        ),
        float_prop!(
            "global_scale",
            "Scale",
            "",
            1.0,
            Some(0.0010000000474974513),
            Some(1000.0),
            Some(0.0010000000474974513),
            Some(1000.0)
        ),
        bool_prop!(
            "bake_space_transform",
            "Apply Transform",
            "Bake space transform into object data, avoids getting unwanted rotations to objects when target space is not aligned with Blender's space (WARNING! experimental option, use at own risk, known to be broken with armatures/animations)",
            false
        ),
        bool_prop!(
            "use_custom_normals",
            "Custom Normals",
            "Import custom normals, if available (otherwise Blender will recompute them)",
            true
        ),
        enum_prop!(
            "colors_type",
            "Vertex Colors",
            "Import vertex color attributes",
            "SRGB",
            ITEMS_IMPORT_SCENE_FBX_COLORS_TYPE
        ),
        bool_prop!(
            "use_image_search",
            "Image Search",
            "Search subdirs for any associated images (WARNING: may be slow)",
            true
        ),
        bool_prop!(
            "use_alpha_decals",
            "Alpha Decals",
            "Treat materials with alpha as decals (no shadow casting)",
            false
        ),
        float_prop!(
            "decal_offset",
            "Decal Offset",
            "Displace geometry of alpha meshes",
            0.0,
            Some(0.0),
            Some(1.0),
            Some(0.0),
            Some(1.0)
        ),
        bool_prop!("use_anim", "Import Animation", "Import FBX animation", true),
        float_prop!(
            "anim_offset",
            "Animation Offset",
            "Offset to apply to animation during import, in frames",
            1.0,
            None,
            None,
            None,
            None
        ),
        bool_prop!(
            "use_subsurf",
            "Subdivision Data",
            "Import FBX subdivision information as subdivision surface modifiers",
            false
        ),
        bool_prop!(
            "use_custom_props",
            "Custom Properties",
            "Import user properties as custom properties",
            true
        ),
        bool_prop!(
            "use_custom_props_enum_as_string",
            "Import Enums As Strings",
            "Store enumeration values as strings",
            true
        ),
        bool_prop!(
            "ignore_leaf_bones",
            "Ignore Leaf Bones",
            "Ignore the last bone at the end of each chain (used to mark the length of the previous bone)",
            false
        ),
        bool_prop!(
            "force_connect_children",
            "Force Connect Children",
            "Force connection of children bones to their parent, even if their computed head/tail positions do not match (can be useful with pure-joints-type armatures)",
            false
        ),
        bool_prop!(
            "automatic_bone_orientation",
            "Automatic Bone Orientation",
            "Try to align the major bone axis with the bone children",
            false
        ),
        enum_prop!(
            "primary_bone_axis",
            "Primary Bone Axis",
            "",
            "Y",
            ITEMS_IMPORT_SCENE_FBX_PRIMARY_BONE_AXIS
        ),
        enum_prop!(
            "secondary_bone_axis",
            "Secondary Bone Axis",
            "",
            "X",
            ITEMS_IMPORT_SCENE_FBX_SECONDARY_BONE_AXIS
        ),
        bool_prop!(
            "use_prepost_rot",
            "Use Pre/Post Rotation",
            "Use pre/post rotation from FBX transform (you may have to disable that in some cases)",
            true
        ),
        enum_prop!(
            "mtl_name_collision_mode",
            "Material Name Collision",
            "Behavior when the name of an imported material conflicts with an existing material",
            "MAKE_UNIQUE",
            ITEMS_IMPORT_SCENE_FBX_MTL_NAME_COLLISION_MODE
        ),
        enum_prop!(
            "axis_forward",
            "Forward",
            "",
            "-Z",
            ITEMS_IMPORT_SCENE_FBX_AXIS_FORWARD
        ),
        enum_prop!("axis_up", "Up", "", "Y", ITEMS_IMPORT_SCENE_FBX_AXIS_UP),
    ],
    dispatch: OpDispatch::Host,
    requires_file_io: true,
    context_requirement: ContextRequirement::Always,
};

/// export_scene.gltf.export_import_convert_lighting_mode items: Lighting Mode.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_IMPORT_CONVERT_LIGHTING_MODE: &[EnumItem] = &[
    EnumItem {
        id: "SPEC",
        label: "Standard",
        description: "Physically-based glTF lighting units (cd, lx, nt)",
    },
    EnumItem {
        id: "COMPAT",
        label: "Unitless",
        description: "Non-physical, unitless lighting. Useful when exposure controls are not available",
    },
    EnumItem {
        id: "RAW",
        label: "Raw (Deprecated)",
        description: "Blender lighting strengths with no conversion",
    },
];

/// export_scene.gltf.export_gltfpack_vpi items: Vertex Position Attributes.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_GLTFPACK_VPI: &[EnumItem] = &[
    EnumItem {
        id: "Integer",
        label: "Integer",
        description: "Use integer attributes for positions",
    },
    EnumItem {
        id: "Normalized",
        label: "Normalized",
        description: "Use normalized attributes for positions",
    },
    EnumItem {
        id: "Floating-point",
        label: "Floating-point",
        description: "Use floating-point attributes for positions",
    },
];

/// export_scene.gltf.export_format items, from the add-on's get_format_items callback with its
/// default preferences (allow_embedded_format off). The RNA type reports no static items, because
/// the callback also offers GLTF_EMBEDDED when that preference is on.
static ITEMS_DYNAMIC_EXPORT_FORMAT: &[EnumItem] = &[
    EnumItem {
        id: "GLB",
        label: "glTF Binary (.glb)",
        description: "Exports a single file, with all data packed in binary form. Most efficient and portable, but more difficult to edit later",
    },
    EnumItem {
        id: "GLTF_SEPARATE",
        label: "glTF Separate (.gltf + .bin + textures)",
        description: "Exports multiple files, with separate JSON, binary and texture data. Easiest to edit later",
    },
];

/// export_scene.gltf.ui_tab items: ui_tab.
static ITEMS_EXPORT_SCENE_GLTF_UI_TAB: &[EnumItem] = &[
    EnumItem {
        id: "GENERAL",
        label: "General",
        description: "General settings",
    },
    EnumItem {
        id: "MESHES",
        label: "Meshes",
        description: "Mesh settings",
    },
    EnumItem {
        id: "OBJECTS",
        label: "Objects",
        description: "Object settings",
    },
    EnumItem {
        id: "ANIMATION",
        label: "Animation",
        description: "Animation settings",
    },
];

/// export_scene.gltf.export_image_format items: Images.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_IMAGE_FORMAT: &[EnumItem] = &[
    EnumItem {
        id: "AUTO",
        label: "Automatic",
        description: "Save PNGs as PNGs, JPEGs as JPEGs, WebPs as WebPs. For other formats, use PNG",
    },
    EnumItem {
        id: "JPEG",
        label: "JPEG Format (.jpg)",
        description: "Save images as JPEGs. (Images that need alpha are saved as PNGs though.) Be aware of a possible loss in quality",
    },
    EnumItem {
        id: "WEBP",
        label: "WebP Format",
        description: "Save images as WebPs as main image (no fallback)",
    },
    EnumItem {
        id: "NONE",
        label: "None",
        description: "Don't export images",
    },
];

/// export_scene.gltf.export_compressed_images_type items: Compressed Images Type.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_COMPRESSED_IMAGES_TYPE: &[EnumItem] = &[
    EnumItem {
        id: "WEBP",
        label: "WebP",
        description: "Use WebP format for compressed textures",
    },
    EnumItem {
        id: "KTX2",
        label: "KTX2",
        description: "Use KTX2 format with BasisU supercompression for compressed textures",
    },
];

/// export_scene.gltf.export_meshopt_extension items: Meshopt Extension.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_MESHOPT_EXTENSION: &[EnumItem] = &[
    EnumItem {
        id: "EXT_meshopt_compression",
        label: "EXT_meshopt_compression",
        description: "Use EXT_meshopt_compression extension for mesh compression",
    },
    EnumItem {
        id: "KHR_meshopt_compression",
        label: "KHR_meshopt_compression",
        description: "Use KHR_meshopt_compression extension for mesh compression",
    },
];

/// export_scene.gltf.export_materials items: Materials.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_MATERIALS: &[EnumItem] = &[
    EnumItem {
        id: "EXPORT",
        label: "Export",
        description: "Export all materials used by included objects",
    },
    EnumItem {
        id: "PLACEHOLDER",
        label: "Placeholder",
        description: "Do not export materials, but write multiple primitive groups per mesh, keeping material slot information",
    },
    EnumItem {
        id: "VIEWPORT",
        label: "Viewport",
        description: "Export minimal materials as defined in Viewport display properties",
    },
    EnumItem {
        id: "NONE",
        label: "No Export",
        description: "Do not export materials, and combine mesh primitive groups, losing material slot information",
    },
];

/// export_scene.gltf.export_vertex_color items: Use Vertex Color.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_VERTEX_COLOR: &[EnumItem] = &[
    EnumItem {
        id: "MATERIAL",
        label: "Material",
        description: "Export vertex color when used by material",
    },
    EnumItem {
        id: "ACTIVE",
        label: "Active",
        description: "Export active vertex color",
    },
    EnumItem {
        id: "NAME",
        label: "Name",
        description: "Export vertex color with this name",
    },
    EnumItem {
        id: "NONE",
        label: "None",
        description: "Do not export vertex color",
    },
];

/// export_scene.gltf.collection_center_mode items: Collection Center.
static ITEMS_EXPORT_SCENE_GLTF_COLLECTION_CENTER_MODE: &[EnumItem] = &[
    EnumItem {
        id: "WORLD_ORIGIN",
        label: "World Origin",
        description: "Export at world origin as scene origin",
    },
    EnumItem {
        id: "CENTER_MASS",
        label: "Center of Mass",
        description: "Export at Collection center of mass of root objects of the collection",
    },
    EnumItem {
        id: "OBJECT_POSITION",
        label: "Object Position",
        description: "Export at object position as scene origin",
    },
    EnumItem {
        id: "INSTANCE_OFFSET",
        label: "Instance Offset",
        description: "Export at collection Instance Offset as scene origin",
    },
];

/// export_scene.gltf.export_sampling_interpolation_fallback items: Sampling Interpolation Fallback.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_SAMPLING_INTERPOLATION_FALLBACK: &[EnumItem] = &[
    EnumItem {
        id: "LINEAR",
        label: "Linear",
        description: "Linear interpolation between keyframes",
    },
    EnumItem {
        id: "STEP",
        label: "Step",
        description: "No interpolation between keyframes",
    },
];

/// export_scene.gltf.export_animation_mode items: Animation Mode.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_ANIMATION_MODE: &[EnumItem] = &[
    EnumItem {
        id: "ACTIONS",
        label: "Actions",
        description: "Export actions (actives and on NLA tracks) as separate animations",
    },
    EnumItem {
        id: "ACTIVE_ACTIONS",
        label: "Active actions merged",
        description: "All the currently assigned actions become one glTF animation",
    },
    EnumItem {
        id: "BROADCAST",
        label: "Broadcast actions",
        description: "Broadcast all compatible actions to all objects. Animated objects will get all actions compatible with them, others will get no animation at all",
    },
    EnumItem {
        id: "NLA_TRACKS",
        label: "NLA Tracks",
        description: "Export individual NLA Tracks as separate animation",
    },
    EnumItem {
        id: "SCENE",
        label: "Scene",
        description: "Export baked scene as a single animation",
    },
];

/// export_scene.gltf.export_negative_frame items: Negative Frames.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_NEGATIVE_FRAME: &[EnumItem] = &[
    EnumItem {
        id: "SLIDE",
        label: "Slide",
        description: "Slide animation to start at frame 0",
    },
    EnumItem {
        id: "CROP",
        label: "Crop",
        description: "Keep only frames above frame 0",
    },
];

/// export_scene.gltf.export_merge_animation items: Merge Animation.
static ITEMS_EXPORT_SCENE_GLTF_EXPORT_MERGE_ANIMATION: &[EnumItem] = &[
    EnumItem {
        id: "NLA_TRACK",
        label: "NLA Track Names",
        description: "Merge by NLA Track Names",
    },
    EnumItem {
        id: "ACTION",
        label: "Actions",
        description: "Merge by Actions",
    },
    EnumItem {
        id: "NONE",
        label: "No Merge",
        description: "Do Not Merge Animations",
    },
];

/// export_scene.gltf (Export glTF 2.0), as stock registers it.
pub static EXPORT_SCENE_GLTF: OpSpec = OpSpec {
    id: "export_scene.gltf",
    label: "Export glTF 2.0",
    description: "Export scene as glTF 2.0 file. Baku's native writer applies the core set: export_format, filepath, copyright, y-up, current frame, the selection/scene-collection/visibility/renderable scope, extras, cameras, lights, meshes (normals, texcoords, tangents, attributes, morph targets), skins and influences, animation range/sampling/optimisation, materials and images, Draco and meshopt. The other properties declared here are stock's schema, not this writer's behaviour: an option it does not implement (export_use_gltfpack, use_active_scene, export_morph_normal, ...) is not applied. Prefer asset.export for the options it names.",
    options: &["PRESET"],
    props: &[
        str_prop!(
            "filepath",
            "File Path",
            "Filepath used for exporting the file",
            "FILE_PATH",
            ""
        ),
        bool_prop!(
            "check_existing",
            "Check Existing",
            "Check and warn on overwriting existing files",
            true
        ),
        enum_prop!(
            "export_import_convert_lighting_mode",
            "Lighting Mode",
            "Optional backwards compatibility for non-standard render engines. Applies to lights",
            "SPEC",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_IMPORT_CONVERT_LIGHTING_MODE
        ),
        str_prop!(
            "gltf_export_id",
            "Identifier",
            "Identifier of caller (in case of add-on calling this exporter). Can be useful in case of Extension added by other add-ons",
            "NONE",
            ""
        ),
        bool_prop!(
            "export_use_gltfpack",
            "Use Gltfpack",
            "Use gltfpack to simplify the mesh and/or compress its textures",
            false
        ),
        bool_prop!(
            "export_gltfpack_tc",
            "KTX2 Compression",
            "Convert all textures to KTX2 with BasisU supercompression",
            true
        ),
        int_prop!(
            "export_gltfpack_tq",
            "Texture Encoding Quality",
            "Texture encoding quality",
            8,
            Some(1.0),
            Some(10.0),
            Some(1.0),
            Some(10.0)
        ),
        float_prop!(
            "export_gltfpack_si",
            "Mesh Simplification Ratio",
            "Simplify meshes targeting triangle count ratio",
            1.0,
            Some(0.0),
            Some(1.0),
            Some(0.0),
            Some(1.0)
        ),
        bool_prop!(
            "export_gltfpack_sa",
            "Aggressive Mesh Simplification",
            "Aggressively simplify to the target ratio disregarding quality",
            false
        ),
        bool_prop!(
            "export_gltfpack_slb",
            "Lock Mesh Border Vertices",
            "Lock border vertices during simplification to avoid gaps on connected meshes",
            false
        ),
        int_prop!(
            "export_gltfpack_vp",
            "Position Quantization",
            "Use N-bit quantization for positions",
            14,
            Some(1.0),
            Some(16.0),
            Some(1.0),
            Some(16.0)
        ),
        int_prop!(
            "export_gltfpack_vt",
            "Texture Coordinate Quantization",
            "Use N-bit quantization for texture coordinates",
            12,
            Some(1.0),
            Some(16.0),
            Some(1.0),
            Some(16.0)
        ),
        int_prop!(
            "export_gltfpack_vn",
            "Normal/Tangent Quantization",
            "Use N-bit quantization for normals and tangents",
            8,
            Some(1.0),
            Some(16.0),
            Some(1.0),
            Some(16.0)
        ),
        int_prop!(
            "export_gltfpack_vc",
            "Vertex Color Quantization",
            "Use N-bit quantization for colors",
            8,
            Some(1.0),
            Some(16.0),
            Some(1.0),
            Some(16.0)
        ),
        enum_prop!(
            "export_gltfpack_vpi",
            "Vertex Position Attributes",
            "Type to use for vertex position attributes",
            "Integer",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_GLTFPACK_VPI
        ),
        bool_prop!(
            "export_gltfpack_noq",
            "Disable Quantization",
            "Disable quantization; produces much larger glTF files with no extensions",
            true
        ),
        bool_prop!(
            "export_gltfpack_kn",
            "Keep Named Nodes",
            "Restrict some optimization to keep named nodes and meshes attached to named nodes so that named nodes can be transformed externally",
            false
        ),
        enum_prop!(
            "export_format",
            "Format",
            "Output format. Binary is most efficient, but JSON may be easier to edit later",
            "GLB",
            ITEMS_DYNAMIC_EXPORT_FORMAT
        ),
        enum_prop!(
            "ui_tab",
            "ui_tab",
            "Export setting categories",
            "GENERAL",
            ITEMS_EXPORT_SCENE_GLTF_UI_TAB
        ),
        str_prop!(
            "export_copyright",
            "Copyright",
            "Legal rights and conditions for the model",
            "NONE",
            ""
        ),
        enum_prop!(
            "export_image_format",
            "Images",
            "Output format for images. PNG is lossless and generally preferred, but JPEG might be preferable for web applications due to the smaller file size. Alternatively they can be omitted if they are not needed",
            "AUTO",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_IMAGE_FORMAT
        ),
        bool_prop!(
            "export_image_add_compressed_images",
            "Create Compressed Images",
            "Creates compressed textures (WebP or KTX2)for every texture. For already compressed textures, nothing happens",
            false
        ),
        bool_prop!(
            "export_compressed_images_fallback",
            "Compressed Images Fallback",
            "For all compressed textures (WebP or KTX2), create a PNG fallback texture",
            false
        ),
        enum_prop!(
            "export_compressed_images_type",
            "Compressed Images Type",
            "Choose the format for compressed textures fallback (WebP or KTX2 with BasisU supercompression)",
            "WEBP",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_COMPRESSED_IMAGES_TYPE
        ),
        bool_prop!(
            "export_use_ktx_compression",
            "Zstandard Compression",
            "Enable Zstandard compression for (UASTC) non-color KTX2 textures",
            false
        ),
        int_prop!(
            "export_ktx_zstd_level",
            "Zstandard Compression Level",
            "Set the Zstandard compression level for (UASTC) non-color KTX2 textures (1 is fastest/lowest ratio, 22 is slowest/highest ratio)",
            1,
            Some(1.0),
            Some(22.0),
            Some(1.0),
            Some(22.0)
        ),
        str_prop!(
            "export_texture_dir",
            "Textures",
            "Folder to place texture files in. Relative to the .gltf file",
            "NONE",
            ""
        ),
        int_prop!(
            "export_jpeg_quality",
            "JPEG Quality",
            "Quality of JPEG export",
            75,
            Some(0.0),
            Some(100.0),
            Some(0.0),
            Some(100.0)
        ),
        int_prop!(
            "export_image_quality",
            "Image Quality",
            "Quality of image export",
            75,
            Some(0.0),
            Some(100.0),
            Some(0.0),
            Some(100.0)
        ),
        bool_prop!(
            "export_keep_originals",
            "Keep Original",
            "Keep original textures files if possible. WARNING: if you use more than one texture, where pbr standard requires only one, only one texture will be used. This can lead to unexpected results",
            false
        ),
        bool_prop!(
            "export_texcoords",
            "UVs",
            "Export UVs (texture coordinates) with meshes",
            true
        ),
        bool_prop!(
            "export_normals",
            "Normals",
            "Export vertex normals with meshes",
            true
        ),
        bool_prop!(
            "export_gn_mesh",
            "Geometry Nodes Instances (Experimental)",
            "Export Geometry nodes instance meshes",
            false
        ),
        bool_prop!(
            "export_meshopt_compression_enable",
            "Meshopt Compression",
            "Compress mesh using Meshopt",
            false
        ),
        enum_prop!(
            "export_meshopt_extension",
            "Meshopt Extension",
            "Extension to use for meshopt compression",
            "EXT_meshopt_compression",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_MESHOPT_EXTENSION
        ),
        bool_prop!(
            "export_draco_mesh_compression_enable",
            "Draco Mesh Compression",
            "Compress mesh using Draco",
            false
        ),
        int_prop!(
            "export_draco_mesh_compression_level",
            "Compression Level",
            "Compression level (0 = most speed, 6 = most compression, higher values currently not supported)",
            6,
            Some(0.0),
            Some(10.0),
            Some(0.0),
            Some(10.0)
        ),
        int_prop!(
            "export_draco_position_quantization",
            "Position Quantization Bits",
            "Quantization bits for position values (0 = no quantization)",
            14,
            Some(0.0),
            Some(30.0),
            Some(0.0),
            Some(30.0)
        ),
        int_prop!(
            "export_draco_normal_quantization",
            "Normal Quantization Bits",
            "Quantization bits for normal values (0 = no quantization)",
            10,
            Some(0.0),
            Some(30.0),
            Some(0.0),
            Some(30.0)
        ),
        int_prop!(
            "export_draco_texcoord_quantization",
            "Texcoord Quantization Bits",
            "Quantization bits for texture coordinate values (0 = no quantization)",
            12,
            Some(0.0),
            Some(30.0),
            Some(0.0),
            Some(30.0)
        ),
        int_prop!(
            "export_draco_color_quantization",
            "Color Quantization Bits",
            "Quantization bits for color values (0 = no quantization)",
            10,
            Some(0.0),
            Some(30.0),
            Some(0.0),
            Some(30.0)
        ),
        int_prop!(
            "export_draco_generic_quantization",
            "Generic Quantization Bits",
            "Quantization bits for generic values like weights or joints (0 = no quantization)",
            12,
            Some(0.0),
            Some(30.0),
            Some(0.0),
            Some(30.0)
        ),
        bool_prop!(
            "export_tangents",
            "Tangents",
            "Export vertex tangents with meshes",
            false
        ),
        enum_prop!(
            "export_materials",
            "Materials",
            "Export materials",
            "EXPORT",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_MATERIALS
        ),
        bool_prop!(
            "export_unused_images",
            "Unused Images",
            "Export images not assigned to any material",
            false
        ),
        bool_prop!(
            "export_unused_textures",
            "Prepare Unused Textures",
            "Export image texture nodes not assigned to any material. This feature is not standard and needs an external extension to be included in the glTF file",
            false
        ),
        enum_prop!(
            "export_vertex_color",
            "Use Vertex Color",
            "How to export vertex color",
            "MATERIAL",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_VERTEX_COLOR
        ),
        str_prop!(
            "export_vertex_color_name",
            "Vertex Color Name",
            "Name of vertex color to export",
            "NONE",
            "Color"
        ),
        bool_prop!(
            "export_all_vertex_colors",
            "Export All Vertex Colors",
            "Export all vertex colors, even if not used by any material. If no Vertex Color is used in the mesh materials, a fake COLOR_0 will be created, in order to keep material unchanged",
            true
        ),
        bool_prop!(
            "export_active_vertex_color_when_no_material",
            "Export Active Vertex Color When No Material",
            "When there is no material on object, export active vertex color",
            true
        ),
        bool_prop!(
            "export_attributes",
            "Attributes",
            "Export Attributes (when starting with underscore)",
            false
        ),
        bool_prop!(
            "use_mesh_edges",
            "Loose Edges",
            "Export loose edges as lines, using the material from the first material slot",
            false
        ),
        bool_prop!(
            "use_mesh_vertices",
            "Loose Points",
            "Export loose points as glTF points, using the material from the first material slot",
            false
        ),
        bool_prop!(
            "export_pointclouds",
            "Point Clouds",
            "Export point clouds",
            true
        ),
        bool_prop!("export_cameras", "Cameras", "Export cameras", false),
        bool_prop!(
            "use_selection",
            "Selected Objects",
            "Export selected objects only",
            false
        ),
        bool_prop!(
            "use_visible",
            "Visible Objects",
            "Export visible objects only",
            false
        ),
        bool_prop!(
            "use_renderable",
            "Renderable Objects",
            "Export renderable objects only",
            false
        ),
        bool_prop!(
            "use_active_collection_with_nested",
            "Include Nested Collections",
            "Include active collection and nested collections",
            true
        ),
        bool_prop!(
            "use_active_collection",
            "Active Collection",
            "Export objects in the active collection only",
            false
        ),
        bool_prop!(
            "use_active_scene",
            "Active Scene",
            "Export active scene only",
            false
        ),
        str_prop!(
            "collection",
            "Source Collection",
            "Export only objects from this collection (and its children)",
            "NONE",
            ""
        ),
        enum_prop!(
            "collection_center_mode",
            "Collection Center",
            "Scene origin of exported collection",
            "WORLD_ORIGIN",
            ITEMS_EXPORT_SCENE_GLTF_COLLECTION_CENTER_MODE
        ),
        str_prop!(
            "collection_center_object",
            "Center Object",
            "Object to use as exported scene origin",
            "NONE",
            ""
        ),
        bool_prop!(
            "export_extras",
            "Custom Properties",
            "Export custom properties as glTF extras",
            false
        ),
        bool_prop!(
            "export_yup",
            "+Y Up",
            "Export using glTF convention, +Y up",
            true
        ),
        bool_prop!(
            "export_apply",
            "Apply Modifiers",
            "Apply modifiers (excluding Armatures) to mesh objects -WARNING: prevents exporting shape keys",
            false
        ),
        bool_prop!(
            "export_shared_accessors",
            "Shared Accessors",
            "Export Primitives using shared accessors for attributes",
            false
        ),
        bool_prop!(
            "export_animations",
            "Animations",
            "Exports active actions and NLA tracks as glTF animations",
            true
        ),
        bool_prop!(
            "export_frame_range",
            "Limit to Playback Range",
            "Clips animations to selected playback range",
            false
        ),
        int_prop!(
            "export_frame_step",
            "Sampling Rate",
            "How often to evaluate animated values (in frames)",
            1,
            Some(1.0),
            Some(120.0),
            Some(1.0),
            Some(120.0)
        ),
        bool_prop!(
            "export_force_sampling",
            "Always Sample Animations",
            "Apply sampling to all animations",
            true
        ),
        enum_prop!(
            "export_sampling_interpolation_fallback",
            "Sampling Interpolation Fallback",
            "Interpolation fallback for sampled animations, when the property is not keyed",
            "LINEAR",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_SAMPLING_INTERPOLATION_FALLBACK
        ),
        bool_prop!(
            "export_pointer_animation",
            "Export Animation Pointer (Experimental)",
            "Export material, Light & Camera animation as Animation Pointer. Available only for baked animation mode 'NLA Tracks' and 'Scene'",
            false
        ),
        enum_prop!(
            "export_animation_mode",
            "Animation Mode",
            "Export Animation mode",
            "ACTIONS",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_ANIMATION_MODE
        ),
        str_prop!(
            "export_nla_strips_merged_animation_name",
            "Merged Animation Name",
            "Name of single glTF animation to be exported",
            "NONE",
            "Animation"
        ),
        bool_prop!(
            "export_def_bones",
            "Export Deformation Bones Only",
            "Export Deformation bones only",
            false
        ),
        bool_prop!(
            "export_hierarchy_flatten_bones",
            "Flatten Bone Hierarchy",
            "Flatten Bone Hierarchy. Useful in case of non decomposable transformation matrix",
            false
        ),
        bool_prop!(
            "export_hierarchy_flatten_objs",
            "Flatten Object Hierarchy",
            "Flatten Object Hierarchy. Useful in case of non decomposable transformation matrix",
            false
        ),
        bool_prop!(
            "export_armature_object_remove",
            "Remove Armature Object",
            "Remove Armature object if possible. If Armature has multiple root bones, object will not be removed",
            false
        ),
        bool_prop!(
            "export_leaf_bone",
            "Add Leaf Bones",
            "Append a final bone to the end of each chain to specify last bone length (use this when you intend to edit the armature from exported data)",
            false
        ),
        bool_prop!(
            "export_optimize_animation_size",
            "Optimize Animation Size",
            "Reduce exported file size by removing duplicate keyframes",
            true
        ),
        bool_prop!(
            "export_optimize_animation_keep_anim_armature",
            "Force Keeping Channels for Bones",
            "If all keyframes are identical in a rig, force keeping the minimal animation. When off, all possible channels for the bones will be exported, even if empty (minimal animation, 2 keyframes)",
            true
        ),
        bool_prop!(
            "export_optimize_animation_keep_anim_object",
            "Force Keeping Channel for Objects",
            "If all keyframes are identical for object transformations, force keeping the minimal animation",
            false
        ),
        bool_prop!(
            "export_optimize_disable_viewport",
            "Disable Viewport for Other Objects",
            "When exporting animations, disable viewport for other objects, for performance",
            false
        ),
        enum_prop!(
            "export_negative_frame",
            "Negative Frames",
            "Negative Frames are slid or cropped",
            "SLIDE",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_NEGATIVE_FRAME
        ),
        bool_prop!(
            "export_anim_slide_to_zero",
            "Set All glTF Animation Starting at 0",
            "Set all glTF animation starting at 0.0s. Can be useful for looping animations",
            false
        ),
        bool_prop!(
            "export_bake_animation",
            "Bake All Objects Animations",
            "Force exporting animation on every object. Can be useful when using constraints or driver. Also useful when exporting only selection",
            false
        ),
        enum_prop!(
            "export_merge_animation",
            "Merge Animation",
            "Merge Animations",
            "ACTION",
            ITEMS_EXPORT_SCENE_GLTF_EXPORT_MERGE_ANIMATION
        ),
        bool_prop!(
            "export_anim_single_armature",
            "Export all Armature Actions",
            "Export all actions, bound to a single armature. WARNING: Option does not support exports including multiple armatures",
            true
        ),
        bool_prop!(
            "export_reset_pose_bones",
            "Reset Pose Bones Between Actions",
            "Reset pose bones between each action exported. This is needed when some bones are not keyed on some animations",
            true
        ),
        bool_prop!(
            "export_current_frame",
            "Use Current Frame as Object Rest Transformations",
            "Export the scene in the current animation frame. When off, frame 0 is used as rest transformations for objects",
            false
        ),
        bool_prop!(
            "export_rest_position_armature",
            "Use Rest Position Armature",
            "Export armatures using rest position as joints' rest pose. When off, current frame pose is used as rest pose",
            true
        ),
        bool_prop!(
            "export_anim_scene_split_object",
            "Split Animation by Object",
            "Export Scene as seen in Viewport, But split animation by Object",
            true
        ),
        bool_prop!(
            "export_skins",
            "Skinning",
            "Export skinning (armature) data",
            true
        ),
        int_prop!(
            "export_influence_nb",
            "Bone Influences",
            "Choose how many Bone influences to export",
            4,
            Some(1.0),
            None,
            Some(1.0),
            None
        ),
        bool_prop!(
            "export_all_influences",
            "Include All Bone Influences",
            "Allow export of all joint vertex influences. Models may appear incorrectly in many viewers",
            false
        ),
        bool_prop!(
            "export_morph",
            "Shape Keys",
            "Export shape keys (morph targets)",
            true
        ),
        bool_prop!(
            "export_morph_normal",
            "Shape Key Normals",
            "Export vertex normals with shape keys (morph targets)",
            true
        ),
        bool_prop!(
            "export_morph_tangent",
            "Shape Key Tangents",
            "Export vertex tangents with shape keys (morph targets)",
            false
        ),
        bool_prop!(
            "export_morph_animation",
            "Shape Key Animations",
            "Export shape keys animations (morph targets)",
            true
        ),
        bool_prop!(
            "export_morph_reset_sk_data",
            "Reset Shape Keys Between Actions",
            "Reset shape keys between each action exported. This is needed when some SK channels are not keyed on some animations",
            true
        ),
        bool_prop!(
            "export_lights",
            "Punctual Lights",
            "Export directional, point, and spot lights. Uses \"KHR_lights_punctual\" glTF extension",
            false
        ),
        bool_prop!(
            "export_try_sparse_sk",
            "Use Sparse Accessor if Better",
            "Try using Sparse Accessor if it saves space",
            true
        ),
        bool_prop!(
            "export_try_omit_sparse_sk",
            "Omitting Sparse Accessor if Data is Empty",
            "Omitting Sparse Accessor if data is empty",
            false
        ),
        bool_prop!(
            "export_gpu_instances",
            "GPU Instances",
            "Export using EXT_mesh_gpu_instancing. Limited to children of a given Empty. Multiple materials might be omitted",
            false
        ),
        bool_prop!(
            "export_action_filter",
            "Filter Actions",
            "Filter Actions to be exported",
            false
        ),
        bool_prop!(
            "export_convert_animation_pointer",
            "Convert TRS/Weights to Animation Pointer",
            "Export TRS and weights as Animation Pointer. Using KHR_animation_pointer extension",
            false
        ),
        bool_prop!(
            "export_nla_strips",
            "Group by NLA Track",
            "When on, multiple actions become part of the same glTF animation if they're pushed onto NLA tracks with the same name. When off, all the currently assigned actions become one glTF animation",
            true
        ),
        bool_prop!(
            "export_original_specular",
            "Export Original PBR Specular",
            "Export original glTF PBR Specular, instead of Blender Principled Shader Specular",
            false
        ),
        bool_prop!(
            "will_save_settings",
            "Remember Export Settings",
            "Store glTF export settings in the Blender project",
            false
        ),
        bool_prop!(
            "export_hierarchy_full_collections",
            "Full Collection Hierarchy",
            "Export full hierarchy, including intermediate collections",
            false
        ),
        bool_prop!(
            "export_extra_animations",
            "Prepare Extra Animations",
            "Export additional animations.\nThis feature is not standard and needs an external extension to be included in the glTF file",
            false
        ),
        int_prop!(
            "export_loglevel",
            "Log Level",
            "Log Level",
            -1,
            None,
            None,
            None,
            None
        ),
        str_prop!("filter_glob", "filter_glob", "", "NONE", "*.glb"),
    ],
    dispatch: OpDispatch::Host,
    requires_file_io: true,
    context_requirement: ContextRequirement::Always,
};

/// import_scene.gltf.export_import_convert_lighting_mode items: Lighting Mode.
static ITEMS_IMPORT_SCENE_GLTF_EXPORT_IMPORT_CONVERT_LIGHTING_MODE: &[EnumItem] = &[
    EnumItem {
        id: "SPEC",
        label: "Standard",
        description: "Physically-based glTF lighting units (cd, lx, nt)",
    },
    EnumItem {
        id: "COMPAT",
        label: "Unitless",
        description: "Non-physical, unitless lighting. Useful when exposure controls are not available",
    },
    EnumItem {
        id: "RAW",
        label: "Raw (Deprecated)",
        description: "Blender lighting strengths with no conversion",
    },
];

/// import_scene.gltf.import_shading items: Shading.
static ITEMS_IMPORT_SCENE_GLTF_IMPORT_SHADING: &[EnumItem] = &[
    EnumItem {
        id: "NORMALS",
        label: "Use Normal Data",
        description: "",
    },
    EnumItem {
        id: "FLAT",
        label: "Flat Shading",
        description: "",
    },
    EnumItem {
        id: "SMOOTH",
        label: "Smooth Shading",
        description: "",
    },
];

/// import_scene.gltf.bone_heuristic items: Bone Dir.
static ITEMS_IMPORT_SCENE_GLTF_BONE_HEURISTIC: &[EnumItem] = &[
    EnumItem {
        id: "BLENDER",
        label: "Blender (best for import/export round trip)",
        description: "Good for re-importing glTFs exported from Blender, and re-exporting glTFs to glTFs after Blender editing. Bone tips are placed on their local +Y axis (in glTF space)",
    },
    EnumItem {
        id: "TEMPERANCE",
        label: "Temperance (average)",
        description: "Decent all-around strategy. A bone with one child has its tip placed on the local axis closest to its child",
    },
    EnumItem {
        id: "FORTUNE",
        label: "Fortune (may look better, less accurate)",
        description: "Might look better than Temperance, but also might have errors. A bone with one child has its tip placed at its child's root. Non-uniform scalings may get messed up though, so beware",
    },
];

/// import_scene.gltf (Import glTF 2.0), as stock registers it.
pub static IMPORT_SCENE_GLTF: OpSpec = OpSpec {
    id: "import_scene.gltf",
    label: "Import glTF 2.0",
    description: "Load a glTF 2.0 file. Baku's native reader applies filepath, import_point_as_pointcloud, import_merge_material_slots, merge_vertices, import_pack_images, import_shading, guess_original_bind_pose and disable_bone_shape. The other properties declared here are stock's schema, not this reader's behaviour: bone_heuristic, import_unused_materials, import_select_created_objects, import_scene_extras, import_scene_as_collection and the rest are not applied. Prefer asset.import for the options it names.",
    options: &["PRESET", "REGISTER", "UNDO"],
    props: &[
        str_prop!(
            "filepath",
            "File Path",
            "Filepath used for importing the file",
            "FILE_PATH",
            ""
        ),
        enum_prop!(
            "export_import_convert_lighting_mode",
            "Lighting Mode",
            "Optional backwards compatibility for non-standard render engines. Applies to lights",
            "SPEC",
            ITEMS_IMPORT_SCENE_GLTF_EXPORT_IMPORT_CONVERT_LIGHTING_MODE
        ),
        str_prop!("filter_glob", "filter_glob", "", "NONE", "*.glb;*.gltf"),
        str_prop!("directory", "directory", "", "DIR_PATH", ""),
        files_prop!("files", "File Path"),
        int_prop!(
            "loglevel",
            "Log Level",
            "Log Level",
            0,
            None,
            None,
            None,
            None
        ),
        bool_prop!(
            "import_pack_images",
            "Pack Images",
            "Pack all images into .blend file",
            true
        ),
        bool_prop!(
            "merge_vertices",
            "Merge Vertices",
            "The glTF format requires discontinuous normals, UVs, and other vertex attributes to be stored as separate vertices, as required for rendering on typical graphics hardware. This option attempts to combine co-located vertices where possible. Currently cannot combine verts with different normals",
            false
        ),
        enum_prop!(
            "import_shading",
            "Shading",
            "How normals are computed during import",
            "NORMALS",
            ITEMS_IMPORT_SCENE_GLTF_IMPORT_SHADING
        ),
        enum_prop!(
            "bone_heuristic",
            "Bone Dir",
            "Heuristic for placing bones. Tries to make bones pretty",
            "BLENDER",
            ITEMS_IMPORT_SCENE_GLTF_BONE_HEURISTIC
        ),
        bool_prop!(
            "disable_bone_shape",
            "Disable Bone Shape",
            "Do not create bone shapes",
            false
        ),
        float_prop!(
            "bone_shape_scale_factor",
            "Bone Shape Scale",
            "Scale factor for bone shapes",
            1.0,
            None,
            None,
            None,
            None
        ),
        bool_prop!(
            "guess_original_bind_pose",
            "Guess Original Bind Pose",
            "Try to guess the original bind pose for skinned meshes from the inverse bind matrices. When off, use default/rest pose as bind pose",
            true
        ),
        bool_prop!(
            "import_webp_texture",
            "Import WebP Textures",
            "If a texture exists in WebP format, loads the WebP texture instead of the fallback PNG/JPEG one",
            false
        ),
        bool_prop!(
            "import_ktx_texture",
            "Import KTX Textures",
            "If a texture exists in KTX format, loads the KTX texture instead of the fallback PNG/JPEG one",
            false
        ),
        bool_prop!(
            "import_unused_materials",
            "Import Unused Materials & Images",
            "Import materials & Images not assigned to any mesh",
            false
        ),
        bool_prop!(
            "import_select_created_objects",
            "Select Imported Objects",
            "Select created objects at the end of the import",
            true
        ),
        bool_prop!(
            "import_scene_extras",
            "Import Scene Extras",
            "Import scene extras as custom properties. Existing custom properties will be overwritten",
            true
        ),
        bool_prop!(
            "import_scene_as_collection",
            "Import Scene as Collection",
            "Import the scene as a collection",
            true
        ),
        bool_prop!(
            "import_merge_material_slots",
            "Merge Material Slot when possible",
            "Merge material slots when possible",
            true
        ),
        bool_prop!(
            "import_point_as_pointcloud",
            "Import Points as Point Cloud",
            "Import mesh with only POINTS primitives as Point Cloud objects",
            false
        ),
    ],
    dispatch: OpDispatch::Host,
    requires_file_io: true,
    context_requirement: ContextRequirement::Always,
};

/// cycles.denoise_animation (Denoise Animation), as stock registers it.
pub static CYCLES_DENOISE_ANIMATION: OpSpec = OpSpec {
    id: "cycles.denoise_animation",
    label: "Denoise Animation",
    description: "Denoise rendered animation sequence using current scene and view layer settings. Requires denoising data passes and output to OpenEXR multilayer files. The native body applies input_filepath and output_filepath (omitted: the scene's render filepath and frame range, with the first scene's first view layer's denoising settings); any other option is refused by name.",
    options: &[],
    props: &[
        str_prop!(
            "input_filepath",
            "Input Filepath",
            "File path for image to denoise. If not specified, uses the render file path and frame range from the scene",
            "FILE_PATH",
            ""
        ),
        str_prop!(
            "output_filepath",
            "Output Filepath",
            "If not specified, renders will be denoised in-place",
            "FILE_PATH",
            ""
        ),
    ],
    dispatch: OpDispatch::Host,
    requires_file_io: true,
    context_requirement: ContextRequirement::Always,
};

/// cycles.merge_images (Merge Images), as stock registers it.
pub static CYCLES_MERGE_IMAGES: OpSpec = OpSpec {
    id: "cycles.merge_images",
    label: "Merge Images",
    description: "Combine OpenEXR multi-layer images rendered with different sample ranges into one image with reduced noise. Stock takes exactly two inputs (input_filepath1, input_filepath2); baku also accepts input_filepaths, a list of further frames the native merge reads, which is declared here because the body accepts it. Every other option is refused by name.",
    options: &[],
    props: &[
        str_prop!(
            "input_filepath1",
            "Input Filepath",
            "File path for image to merge",
            "FILE_PATH",
            ""
        ),
        str_prop!(
            "input_filepath2",
            "Input Filepath",
            "File path for image to merge",
            "FILE_PATH",
            ""
        ),
        // A baku extension: stock's operator declares two paths, the native merge takes a list.
        PropSpec {
            name: "input_filepaths",
            label: "Input Filepaths",
            description: "Further images to merge, beyond input_filepath1 and input_filepath2 (a baku extension; stock's operator takes two).",
            kind: PropKind::Collection,
            subtype: "NONE",
            array_length: 0,
            is_enum_flag: false,
            default: PropDefault::Flags(&[]),
            min: None,
            max: None,
            soft_min: None,
            soft_max: None,
            items: &[],
            is_hidden: false,
            is_required: false,
            options: &[],
        },
        str_prop!(
            "output_filepath",
            "Output Filepath",
            "File path for merged image",
            "FILE_PATH",
            ""
        ),
    ],
    dispatch: OpDispatch::Host,
    requires_file_io: true,
    context_requirement: ContextRequirement::Always,
};

/// cycles.use_shading_nodes (Use Nodes), as stock registers it.
pub static CYCLES_USE_SHADING_NODES: OpSpec = OpSpec {
    id: "cycles.use_shading_nodes",
    label: "Use Nodes",
    description: "Enable nodes on a light. Stock's poll is context.light: the operator needs an active light object and switches use_nodes on for that light's data, touching no other data-block. Without one it does not poll (schema.describe's poll_error says so); there is no material or world fallback.",
    options: &[],
    props: &[],
    dispatch: OpDispatch::Host,
    requires_file_io: false,
    context_requirement: ContextRequirement::ActiveLight,
};

/// The seven host-dispatched endpoints, in Blender registration order.
pub static SPECS: &[OpSpec] = &[
    EXPORT_SCENE_FBX,
    IMPORT_SCENE_FBX,
    EXPORT_SCENE_GLTF,
    IMPORT_SCENE_GLTF,
    CYCLES_DENOISE_ANIMATION,
    CYCLES_MERGE_IMAGES,
    CYCLES_USE_SHADING_NODES,
];
