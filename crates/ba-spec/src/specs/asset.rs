//! Asset specs: a library .blend's contents (asset.library), its data-blocks appended or
//! linked (asset.load), its asset catalogs (asset.catalog) and exchange-format export
//! (asset.export). A .blend file itself is written by session.save.
//!
//! Handler contract (RS-12): resolution of AUTO from the file extension happens in Rust;
//! format support errors name the extension and the supported formats.

use crate::schema::{CommandExample, CommandPlane, CommandSpec};
use serde_json::{Value, json};

const EXPORT_FORMATS: &[&str] = &["GLB", "GLTF", "GLTF_SEPARATE", "USD", "ALEMBIC", "OBJ", "STL", "PLY", "FBX"];

fn format_description() -> Value {
    json!({
        "type": "string",
        "enum": EXPORT_FORMATS,
        "description": "Exchange format; omit it to infer from the extension: GLB .glb, GLTF .gltf (.gltf + .bin including images), GLTF_SEPARATE .gltf (.gltf + .bin + image files), USD .usd/.usda/.usdc/.usdz, ALEMBIC .abc, OBJ .obj, STL .stl, PLY .ply, FBX .fbx. The format and extension must match."
    })
}

/// One data-block marked as an asset, as the library stores it.
fn asset_entry() -> Value {
    json!({
        "type": "object",
        "properties": {
            "type": {"type": "string", "description": "bpy.data collection the data-block lives in."},
            "name": {"type": "string"},
            "description": {"type": "string"},
            "author": {"type": "string"},
            "license": {"type": "string"},
            "catalog_id": {"type": "string", "description": "Catalog UUID; all zeros when the asset has no catalog."},
            "catalog": {"type": "string", "description": "Catalog path from the library's blender_assets.cats.txt; the simple name the .blend stored when that file does not list the id; empty when unassigned."},
            "tags": {"type": "array", "items": {"type": "string"}}
        },
        "required": ["type", "name", "description", "author", "license", "catalog_id", "catalog", "tags"],
        "additionalProperties": false
    })
}

/// A data-block by its bpy.data collection and name.
fn datablock_ref() -> Value {
    json!({
        "type": "object",
        "properties": {"type": {"type": "string"}, "name": {"type": "string"}},
        "required": ["type", "name"],
        "additionalProperties": false
    })
}

/// A catalog of a library's blender_assets.cats.txt.
fn catalog_entry() -> Value {
    json!({
        "type": "object",
        "properties": {
            "id": {"type": "string", "description": "UUID an asset's asset_data.catalog_id holds."},
            "path": {"type": "string", "description": "Catalog path, e.g. 'character/hero'."},
            "simple_name": {"type": "string"}
        },
        "required": ["id", "path", "simple_name"],
        "additionalProperties": false
    })
}

fn loaded() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "Absolute path read."},
            "link": {"type": "boolean"},
            "override": {"type": "boolean"},
            "datablocks": {
                "type": "object",
                "additionalProperties": {"type": "array", "items": {"type": "string"}},
                "description": "Final names per bpy.data collection (Blender suffixes a name already in use), or the overrides' names with override."
            },
            "loaded_count": {"type": "integer", "minimum": 0},
            "shadowed": {
                "type": "array",
                "items": datablock_ref(),
                "description": "Loaded data-blocks whose name another data-block of that type also uses, so a lookup by name may find the other one."
            },
            "not_in_scene": {
                "type": "array",
                "items": datablock_ref(),
                "description": "Loaded collections and objects that no scene references, so they are in the file but would not render; link them into a collection. Absent when everything loaded is in a scene."
            },
            "libraries": {"type": "array", "items": {"type": "string"}, "description": "Absolute paths of the libraries this session links data from."},
            "warnings": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Non-fatal import warnings (e.g. unreachable nodes, optional BasisU fallback)."
            },
            "elapsed_ms": {"type": "number"}
        },
        "required": ["path", "link", "override", "datablocks", "loaded_count", "shadowed", "libraries", "elapsed_ms"],
        "additionalProperties": false
    })
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            name: "asset.library".into(),
            category: "asset".into(),
            summary: "Lists a library .blend's data-blocks, assets and catalogs without opening it. → asset.load: bring them in.".into(),
            description: "Reads the file's index only; the session's data is untouched.\ndatablocks holds the names per bpy.data collection ('objects', 'collections', 'materials', 'actions', ...); types limits it to the collections named.\nassets lists the data-blocks marked as assets with description, author, license, tags and catalog; assets_only drops everything else.\ncatalogs lists what the library's blender_assets.cats.txt defines.\nIn a script: D.libraries.load(path) returns the same listing, and D.libraries.load(path, {assets_only: true}) the same one filtered to assets.".into(),
            side_effects: "None.".into(),
            cost_hint: "One file-index read, independent of scene size.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute or session-relative path of a .blend library."
                    },
                    "assets_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "List only data-blocks marked as assets."
                    },
                    "types": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1},
                        "description": "bpy.data collection names to list ('objects', 'collections', ...); omit for every linkable type."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute path read."},
                    "version": {"type": "array", "items": {"type": "integer"}, "description": "Blender version that wrote the file: major, minor, subversion."},
                    "datablocks": {
                        "type": "object",
                        "additionalProperties": {"type": "array", "items": {"type": "string"}},
                        "description": "Names per bpy.data collection; empty types are left out."
                    },
                    "assets": {"type": "array", "items": asset_entry()},
                    "catalogs": {"type": "array", "items": catalog_entry()},
                    "datablock_count": {"type": "integer", "minimum": 0},
                    "asset_count": {"type": "integer", "minimum": 0},
                    "elapsed_ms": {"type": "number"}
                },
                "required": ["path", "version", "datablocks", "assets", "catalogs", "datablock_count", "asset_count", "elapsed_ms"],
                "additionalProperties": false
            }),
            examples: vec![
                CommandExample {
                    params: json!({"path": "/assets/characters.blend"}),
                    note: "Everything the library contains".into()
                },
                CommandExample {
                    params: json!({"path": "/assets/characters.blend", "assets_only": true, "types": ["collections"]}),
                    note: "Only the collections marked as assets".into()
                }
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "asset.load".into(),
            category: "asset".into(),
            summary: "Loads a glTF scene or appends or links named data-blocks from a .blend. → asset.library: what it offers.".into(),
            description: "For .glb and .gltf, pass only path to import into the current scene. For a .blend, datablocks names what to load per bpy.data collection: {\"collections\": [\"Hero\"], \"materials\": [\"Skin\"]}.\nDependencies come along once, so a rigged character keeps its armature, meshes, actions, drivers, constraints, modifiers, materials and custom properties.\nFor .blend libraries, nothing is instantiated: loaded data is file-level, so link it into a scene collection to see or render it (C.scene.collection.children.link / .objects.link), as bpy.data.libraries.load does, and what no scene references comes back in not_in_scene.\nA name the library has not got raises NotFound and loads nothing.\nLinked data is read-only; override: true (link only) creates a fully editable library override of each named data-block's hierarchy, puts it in the scene collection and returns the overrides instead.\nIn a script: D.libraries.load(path, {collections: ['Hero'], link: true, override: true}).".into(),
            side_effects: "Adds the data-blocks and their dependencies; link adds a Library entry; override adds local override data-blocks to the scene collection. Marks the scene dirty. An override Blender refuses for a data-block type leaves the linked data loaded and names it in the error.".into(),
            cost_hint: "Grows with the data-blocks loaded and their dependencies; one file read.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute or session-relative path of a .blend library or glTF scene."
                    },
                    "datablocks": {
                        "title": "{collection: [names]}, as asset.library lists them",
                        "type": "object",
                        "minProperties": 1,
                        "additionalProperties": {
                            "type": "array",
                            "items": {"type": "string", "minLength": 1},
                            "minItems": 1
                        },
                        "description": "Names to load per bpy.data collection, as asset.library reports them: {\"objects\": [\"Hero\"], \"collections\": [\"Set\"]}."
                    },
                    "link": {
                        "type": "boolean",
                        "default": false,
                        "description": "Link as a live reference to the library instead of appending an editable copy."
                    },
                    "override": {
                        "type": "boolean",
                        "default": false,
                        "description": "With link: also create a fully editable library override of each named data-block's hierarchy and return the overrides."
                    },
                    "relative": {
                        "type": "boolean",
                        "default": false,
                        "description": "Store the library path relative to this .blend."
                    },
                    "assets_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "Load only data-blocks marked as assets; a name that is not an asset is then not found."
                    },
                    "reuse_local": {
                        "type": "boolean",
                        "default": false,
                        "description": "Append: reuse an unmodified data-block appended from the same library before instead of appending a second copy."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            result_schema:loaded(),
            examples: vec![
                CommandExample {
                    params: json!({"path": "/assets/characters.blend", "datablocks": {"collections": ["Hero"]}}),
                    note: "Append a rigged character with its rig, actions and materials".into()
                },
                CommandExample {
                    params: json!({"path": "/assets/characters.blend", "datablocks": {"collections": ["Hero"]}, "link": true, "override": true}),
                    note: "Link the same character and make it posable".into()
                },
                CommandExample {
                    params: json!({"path": "/assets/looks.blend", "datablocks": {"materials": ["Skin"], "objects": ["KeyLight"]}}),
                    note: "Append a material and a light preset by name".into()
                }
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Always,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "asset.import".into(),
            category: "asset".into(),
            summary: "Imports a glTF, USD, Alembic, OBJ, STL, PLY or FBX scene. → asset.library: what a .blend holds.".into(),
            description: "Creates editable objects with their meshes, materials, textures, cameras, lights and animation, and selects the objects it created. The loaded_count counts objects; datablocks lists the supporting data too. Non-fatal problems (a node the reader cannot build, a texture it must decode) come back in warnings; they do not fail the import.
For .blend libraries use asset.load with datablocks; for the stock operator's full option set (export_scene.gltf, import_scene.gltf in script.run) see schema.describe.
Like asset.export this may be submitted as a background job: background: true returns {job_id} at once and job.wait blocks for the result.".into(),
            side_effects: "Reads the asset and its local resources (buffers, images) and adds data-blocks; marks the scene dirty and selects the imported objects.".into(),
            cost_hint: "Grows with geometry, textures, image decoding and keyframes.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Absolute or session-relative path to a .glb, .gltf, .usd, .usda, .usdc, .usdz, .abc, .obj, .stl, .ply or .fbx file."
                    },
                    "scale": {"type":"number","minimum":0.0001,"maximum":1000,"description":"Alembic and USD: global import scale."},
                    "relative_path": {"type":"boolean","description":"Alembic: prefer a path relative to the current .blend if the archive is beside it."},
                    "set_frame_range": {"type":"boolean","description":"Alembic: set the scene frame range from the archive or file sequence."},
                    "validate_meshes": {"type":"boolean","description":"Alembic: validate geometry. Index and size safety checks always run."},
                    "always_add_cache_reader": {"type":"boolean","description":"Alembic: attach cache readers even for static objects."},
                    "is_sequence": {"type":"boolean","description":"Alembic: resolve one numbered archive per frame."},
                    "use_anim": {
                        "type": "boolean",
                        "default": true,
                        "description": "For FBX, import animation takes as editable actions. Turn off to import the model without its actions."
                    },
                    "anim_offset": {
                        "type": "number",
                        "default": 0,
                        "description": "For FBX, shift the imported animation by this many frames."
                    },
                    "import_guide": {"type":"boolean","default":false,"description":"USD: guide geometry."},
                    "import_proxy": {"type":"boolean","default":false,"description":"USD: proxy geometry."},
                    "import_render": {"type":"boolean","default":true,"description":"USD: render geometry."},
                    "import_visible_only": {"type":"boolean","default":true,"description":"USD: only visible prims."},
                    "import_defined_only": {"type":"boolean","default":true,"description":"USD: only defined prims."},
                    "create_collection": {"type":"boolean","default":false,"description":"USD: put the objects in a new collection."},
                    "import_subdivision": {"type":"boolean","default":false,"description":"USD: Subdivision modifiers for subdivision meshes."},
                    "support_scene_instancing": {"type":"boolean","default":true,"description":"USD: instances as collection instances."},
                    "import_all_materials": {"type":"boolean","default":false,"description":"USD: also materials nothing binds."},
                    "import_materials": {"type":"boolean","default":true,"description":"USD: materials."},
                    "import_usd_preview": {"type":"boolean","default":true,"description":"USD: UsdPreviewSurface node graphs."},
                    "set_material_blend": {"type":"boolean","default":true,"description":"USD: blended render method for transparent materials."},
                    "create_world_material": {"type":"boolean","default":true,"description":"USD: world nodes from a dome light."},
                    "merge_parent_xform": {"type":"boolean","default":true,"description":"USD: merge an Xform with its only child."},
                    "apply_unit_conversion_scale": {"type":"boolean","default":true,"description":"USD: scale by the stage unit."},
                    "import_meshes": {"type":"boolean","default":true,"description":"USD: meshes."},
                    "import_points": {"type":"boolean","default":true,"description":"USD: point clouds."},
                    "import_curves": {"type":"boolean","default":true,"description":"USD: curves."},
                    "import_cameras": {"type":"boolean","default":true,"description":"USD: cameras."},
                    "import_lights": {"type":"boolean","default":true,"description":"USD: lights."},
                    "import_volumes": {"type":"boolean","default":true,"description":"USD: volumes."},
                    "import_shapes": {"type":"boolean","default":true,"description":"USD: implicit shapes as meshes."},
                    "import_skeletons": {"type":"boolean","default":true,"description":"USD: armatures and skinning."},
                    "import_blendshapes": {"type":"boolean","default":true,"description":"USD: blend shapes as shape keys."},
                    "read_mesh_uvs": {"type":"boolean","default":true,"description":"USD: UV maps."},
                    "read_mesh_colors": {"type":"boolean","default":true,"description":"USD: color attributes."},
                    "read_mesh_attributes": {"type":"boolean","default":true,"description":"USD: other mesh attributes."},
                    "mtl_purpose": {"type":"string","enum":["MTL_ALL_PURPOSE","MTL_PREVIEW","MTL_FULL"],"default":"MTL_FULL","description":"USD: which material binding purpose to read."},
                    "mtl_name_collision_mode": {"type":"string","enum":["MAKE_UNIQUE","REFERENCE_EXISTING"],"default":"MAKE_UNIQUE","description":"USD: what a material with a taken name does."},
                    "import_textures_mode": {"type":"string","enum":["IMPORT_NONE","IMPORT_PACK","IMPORT_COPY"],"default":"IMPORT_PACK","description":"USD: what happens to textures inside packages."},
                    "tex_name_collision_mode": {"type":"string","enum":["USE_EXISTING","OVERWRITE"],"default":"USE_EXISTING","description":"USD: what a copied texture with a taken name does."},
                    "property_import_mode": {"type":"string","enum":["NONE","USER","ALL"],"default":"ALL","description":"USD: which custom attributes become ID properties."},
                    "import_textures_dir": {"type":"string","description":"USD: where IMPORT_COPY writes textures."},
                    "prim_path_mask": {"type":"string","description":"USD: import only these prim paths and their descendants."},
                    "light_intensity_scale": {"type":"number","description":"USD: multiply light energies."},
                    "import_point_as_pointcloud": {
                        "type": "boolean",
                        "default": false,
                        "description": "Import mesh primitives with only POINTS as Blender point clouds instead of mesh vertices."
                    },
                    "import_merge_material_slots": {
                        "type": "boolean",
                        "default": true,
                        "description": "Reuse one material slot for primitives that share a material. Slots are not merged when the file carries KHR_materials_variants: each variant needs its own slot, so a merged slot would lose the per-primitive material mapping."
                    },
                    "import_pack_images": {
                        "type": "boolean",
                        "default": true,
                        "description": "Pack the images the file references into the .blend, so it opens without the source texture files. false leaves them as external files, which a later save or export must still find."
                    },
                    "merge_vertices": {
                        "type": "boolean",
                        "default": false,
                        "description": "Merge vertices that share a position (glTF's per-vertex indexing) into one vertex, which rewrites the mesh topology: off, a mesh keeps glTF's split vertices and its imported normals/UVs exactly."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            result_schema: loaded(),
            examples: vec![
                CommandExample {
                    params: json!({"path": "/assets/hero.glb"}),
                    note: "Import an editable model into the scene".into()
                },
                CommandExample {
                    params: json!({"path": "/assets/set.glb", "import_point_as_pointcloud": true, "background": true}),
                    note: "Import a large set as a background job and wait for it".into()
                }
            ],
            mutating: true,
            scene_write: crate::schema::SceneWrite::Always,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "asset.catalog".into(),
            category: "asset".into(),
            summary: "Reads and creates a library's asset catalogs (blender_assets.cats.txt). → asset.library: list them.".into(),
            description: "Catalogs are the folder tree an asset browser shows. They live in a blender_assets.cats.txt file beside the library, not in the .blend, and Blender's own operator (asset.catalog_new) needs an asset browser, so ba owns that file.\ncreate adds a catalog for each path it has not got yet ('character/hero', nested paths included) with a fresh UUID; a path already in the file keeps its UUID, so the same path twice is one catalog.\nLines already in the file are never rewritten, only appended to; the VERSION header is written when the file is created.\npath is the library .blend (saved or not) or the directory holding the file.\nIn a script, use D.libraries.catalog(datablock, 'character/hero') instead: it does this and sets the data-block's catalog_id in one call.".into(),
            side_effects: "With create, appends to blender_assets.cats.txt beside the library. Scene data is untouched.".into(),
            cost_hint: "One small text file read, and one write with create.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The library .blend, or the directory holding blender_assets.cats.txt."
                    },
                    "create": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1},
                        "description": "Catalog paths to add if missing, '/'-separated ('character/hero')."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "file": {"type": "string", "description": "Absolute path of the catalog definition file."},
                    "exists": {"type": "boolean", "description": "Whether the file existed before this call."},
                    "catalogs": {"type": "array", "items": catalog_entry()},
                    "created": {"type": "array", "items": {"type": "string"}, "description": "Catalog paths this call added."}
                },
                "required": ["file", "exists", "catalogs", "created"],
                "additionalProperties": false
            }),
            examples: vec![
                CommandExample {
                    params: json!({"path": "/assets/characters.blend"}),
                    note: "The catalogs this library defines".into()
                },
                CommandExample {
                    params: json!({"path": "/assets/characters.blend", "create": ["character/hero"]}),
                    note: "Add a catalog and get its UUID".into()
                }
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
        CommandSpec {
            name: "asset.export".into(),
            category: "asset".into(),
            summary: "Exports objects to glTF/GLB, USD, Alembic, OBJ, STL, PLY or FBX. → session.save: a .blend.".into(),
            description: "The extension sets the format; an explicit format must match.\nGLB, GLTF and FBX keep supported skins and shape keys and animate by default when the scene contains actions. USD and OBJ animate only on request; animated OBJ writes one file per frame. STL and PLY write the current geometry. Alembic writes evaluated transforms and geometry over the scene range by default and stores repeated static data once.\nExporter warnings, including unsupported nodes or missing images, are returned. asset.import reads exchange files; asset.load reads .blend data-blocks.\nWith background: true, use job.wait with the returned job_id.".into(),
            side_effects: "Writes or overwrites the destination file plus sidecars (.bin, textures directory, .mtl). glTF is written in a hidden .ba-export-<stem>-<hex> directory beside it and moved into place; a crash while a multi-file .gltf moves in can leave that directory, whose .ba-previous holds the replaced files under their names to move back.".into(),
            cost_hint: "Grows with geometry, animation length and format.".into(),
            params_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Destination path; creates missing parent directories. Use .glb, .gltf, .usd/.usdc (binary USD), .usda (ASCII USD), .usdz (packaged USD), .abc, .obj, .stl, .ply or .fbx."
                    },
                    "format": format_description(),
                    "start": {"type":"integer","description":"Alembic: first frame; defaults to the scene's start frame."},
                    "end": {"type":"integer","description":"Alembic: last frame; defaults to the scene's end frame."},
                    "xsamples": {"type":"integer","minimum":1,"maximum":128,"description":"Alembic: transform samples per frame."},
                    "gsamples": {"type":"integer","minimum":1,"maximum":128,"description":"Alembic: geometry samples per frame."},
                    "sh_open": {"type":"number","minimum":-1,"maximum":1,"description":"Alembic: shutter opens at this offset from each frame."},
                    "sh_close": {"type":"number","minimum":-1,"maximum":1,"description":"Alembic: shutter closes at this offset from each frame."},
                    "flatten": {"type":"boolean","description":"Alembic: write world transforms without parent hierarchy."},
                    "visible_objects_only": {"type":"boolean","description":"Alembic: export visible objects only."},
                    "visible_objects": {"type":"boolean","description":"Alembic: export visible objects only."},
                    "uvs": {"type":"boolean","description":"Alembic: include UV maps."},
                    "packuv": {"type":"boolean","description":"Alembic: merge equal UV coordinates."},
                    "normals": {"type":"boolean","description":"Alembic: include polygon normals."},
                    "vcolors": {"type":"boolean","description":"Alembic: include color attributes."},
                    "face_sets": {"type":"boolean","description":"Alembic: include per-material face sets."},
                    "subdiv_schema": {"type":"boolean","description":"Alembic: write meshes as SubD geometry."},
                    "apply_subdiv": {"type":"boolean","description":"Alembic: apply the trailing subdivision modifier to exported geometry."},
                    "curves_as_mesh": {"type":"boolean","description":"Alembic: convert curves to meshes."},
                    "global_scale": {"type":"number","minimum":0.0001,"maximum":1000,"description":"Alembic: scale the exported scene about its origin."},
                    "triangulate": {"type":"boolean","description":"Alembic: triangulate polygons."},
                    "root_prim_path": {"type":"string","description":"USD: path of the root prim."},
                    "author_blender_name": {"type":"boolean","description":"USD: write object and data names as user properties."},
                    "allow_unicode": {"type":"boolean","description":"USD: keep Unicode letters in prim names."},
                    "custom_properties_namespace": {"type":"string","description":"USD: namespace of exported custom properties."},
                    "accessibility_label": {"type":"string","description":"USD: accessibility label of the default prim."},
                    "accessibility_description": {"type":"string","description":"USD: accessibility description of the default prim."},
                    "export_meshes": {"type":"boolean","description":"USD: include meshes."},
                    "export_lights": {"type":"boolean","description":"USD: include lights."},
                    "export_cameras": {"type":"boolean","description":"USD: include cameras."},
                    "export_curves": {"type":"boolean","description":"USD: include curves."},
                    "export_points": {"type":"boolean","description":"USD: include point clouds."},
                    "export_volumes": {"type":"boolean","description":"USD: include volumes."},
                    "export_armatures": {"type":"boolean","description":"USD: include armatures and skinning."},
                    "only_deform_bones": {"type":"boolean","description":"USD: write only deforming bones and their parents."},
                    "export_shapekeys": {"type":"boolean","description":"USD: include shape keys as blend shapes."},
                    "export_uvmaps": {"type":"boolean","description":"USD: include UV maps."},
                    "rename_uvmaps": {"type":"boolean","description":"USD: rename the active UV map to st."},
                    "export_normals": {"type":"boolean","description":"USD: include normals."},
                    "export_materials": {"type":"boolean","description":"USD: include materials."},
                    "export_mesh_colors": {"type":"boolean","description":"USD: include color attributes."},
                    "export_subdivision": {"type":"string","enum":["IGNORE","TESSELLATE","BEST_MATCH"],"description":"USD: how subdivision modifiers are written."},
                    "triangulate_meshes": {"type":"boolean","description":"USD: triangulate polygons."},
                    "merge_parent_xform": {"type":"boolean","description":"USD: write data on the object's own prim where possible."},
                    "xform_op_mode": {"type":"string","enum":["TRS","TOS","MAT"],"description":"USD: transform operator layout."},
                    "convert_orientation": {"type":"boolean","description":"USD: convert the up and forward axes."},
                    "export_global_forward_selection": {"type":"string","enum":["X","Y","Z","NEGATIVE_X","NEGATIVE_Y","NEGATIVE_Z"],"description":"USD: forward axis when converting orientation."},
                    "export_global_up_selection": {"type":"string","enum":["X","Y","Z","NEGATIVE_X","NEGATIVE_Y","NEGATIVE_Z"],"description":"USD: up axis when converting orientation."},
                    "convert_scene_units": {"type":"string","enum":["METERS","KILOMETERS","CENTIMETERS","MILLIMETERS","INCHES","FEET","YARDS","CUSTOM"],"description":"USD: stage units."},
                    "meters_per_unit": {"type":"number","exclusiveMinimum":0,"description":"USD: stage units for CUSTOM."},
                    "relative_paths": {"type":"boolean","description":"USD: reference files relative to the stage."},
                    "generate_preview_surface": {"type":"boolean","description":"USD: write a UsdPreviewSurface network."},
                    "generate_materialx_network": {"type":"boolean","description":"USD: write a MaterialX network."},
                    "convert_world_material": {"type":"boolean","description":"USD: write the world as a dome light."},
                    "export_textures": {"type":"boolean","description":"USD: copy textures beside the stage."},
                    "export_textures_mode": {"type":"string","enum":["KEEP","PRESERVE","NEW"],"description":"USD: how textures are referenced or copied."},
                    "overwrite_textures": {"type":"boolean","description":"USD: overwrite existing texture files."},
                    "usdz_downscale_size": {"type":"string","enum":["KEEP","256","512","1024","2048","4096","CUSTOM"],"description":"USD: largest texture side in USDZ."},
                    "usdz_downscale_custom_size": {"type":"integer","minimum":64,"maximum":16384,"description":"USD: texture side for CUSTOM."},
                    "incremental_frames": {"type":"integer","minimum":0,"description":"USD: save interval in frames; the written stage is the same."},
                    "export_hair": {"type":"boolean","description":"Alembic and USD: include legacy hair particle systems."},
                    "export_particles": {"type":"boolean","description":"Alembic: include non-hair particle systems."},
                    "evaluation_mode": {"type":"string","enum":["RENDER","VIEWPORT"],"description":"Alembic and USD: evaluate using render or viewport modifier and visibility settings."},
                    "collection": {"type":"string","description":"Alembic and USD: export only the objects of this collection."},
                    "orcos": {"type":"boolean","description":"Alembic: include generated coordinates (Pref) of meshes with shape keys."},
                    "use_instancing": {"type":"boolean","description":"Alembic and USD: write repeated collection instance members as instances."},
                    "export_custom_properties": {"type":"boolean","description":"Alembic and USD: include custom properties as user properties."},
                    "quad_method": {"type":"string","enum":["BEAUTY","FIXED","FIXED_ALTERNATE","SHORTEST_DIAGONAL","LONGEST_DIAGONAL"],"description":"Alembic and USD: how triangulation splits quads."},
                    "ngon_method": {"type":"string","enum":["BEAUTY","CLIP"],"description":"Alembic and USD: how triangulation splits n-gons."},
                    "gltf_compression": {
                        "type": "string",
                        "enum": ["none", "meshopt", "draco"],
                        "default": "none",
                        "description": "Mesh compression for .glb and .gltf: EXT_meshopt_compression or KHR_draco_mesh_compression. The reader must support the chosen extension. Native exports with skins or shape keys require none."
                    },
                    "objects": {
                        "type": "array",
                        "items": {"type": "string", "minLength": 1},
                        "description": "Object names to export. The previous selection is preserved; a name the scene has not got is refused before anything is written. Omit (with selected_only off) to export every object in the scene except the bone custom shapes an armature uses for display; hidden-in-render objects are included unless the exporter's own use_renderable option is on."
                    },
                    "selected_only": {
                        "type": "boolean",
                        "default": false,
                        "description": "Export the objects selected in the view layer (including hidden-in-render ones); not usable together with objects."
                    },
                    "apply_modifiers": {
                        "type": "boolean",
                        "default": true,
                        "description": "Write modifier results instead of base meshes. Native GLB and GLTF keep supported skins and shape keys either way and reject false when other modifiers are present. USD and Alembic always write modifier results and reject false."
                    },
                    "export_animations": {
                        "type": "boolean",
                        "description": "Include animation. Defaults to on for GLB, glTF and FBX when the document contains actions. Frame bounds also enable animation; STL and PLY do not support it."
                    },
                    "add_leaf_bones": {
                        "type": "boolean",
                        "default": false,
                        "description": "FBX only: append terminal bones to preserve the lengths of chain-end bones."
                    },
                    "bake_anim_use_all_actions": {
                        "type": "boolean",
                        "default": true,
                        "description": "FBX only: write a take for each action compatible with an animated object."
                    },
                    "bake_anim_use_nla_strips": {
                        "type": "boolean",
                        "default": true,
                        "description": "FBX only: write a separate take for each unmuted NLA strip."
                    },
                    "bake_anim_force_startend_keying": {
                        "type": "boolean",
                        "default": true,
                        "description": "FBX only: preserve endpoint keys at the start and end of each take."
                    },
                    "export_animation_mode": {
                        "type": "string",
                        "enum": ["ACTIONS", "NLA_TRACKS", "ACTIVE_ACTIONS", "SCENE"],
                        "default": "ACTIONS",
                        "description": "glTF animation export mode. Defaults to Blender 5.3's ACTIONS unless frame_start or frame_end is supplied without a mode, which selects SCENE. ACTIONS exports compatible actions; ACTIVE_ACTIONS exports only bound actions; NLA_TRACKS exports unmuted NLA tracks; SCENE samples the evaluated scene over the frame range into one animation."
                    },
                    "export_force_sampling": {
                        "type": "boolean",
                        "default": false,
                        "description": "glTF only: sample curves at every frame, as Blender's operator does by default, and name each clip after its action. When off, keys that glTF can represent exactly are written as authored (STEP, LINEAR or CUBICSPLINE)."
                    },
                    "export_vertex_color": {
                        "type": "string",
                        "enum": ["MATERIAL", "ACTIVE", "NAME", "NONE", "ALL"],
                        "default": "MATERIAL",
                        "description": "glTF vertex color export: MATERIAL selects the attribute materials use, ACTIVE the active/default attribute, NAME the attribute named by export_vertex_color_name, and NONE disables colors. ALL is a Baku extension that exports all color attributes with the active/default attribute first."
                    },
                    "export_all_vertex_colors": {
                        "type": "boolean",
                        "default": true,
                        "description": "glTF only: export all color attributes ordered COLOR_0, COLOR_1, ... instead of only the selected one."
                    },
                    "export_vertex_color_name": {
                        "type": "string",
                        "minLength": 1,
                        "description": "glTF only: color attribute to export as COLOR_0 when export_vertex_color is NAME."
                    },
                    "frame_start": {"type": "integer", "description": "First frame of the exported animation; implies export_animations. Defaults to the scene range. Rejected for STL and PLY."},
                    "frame_end": {"type": "integer", "description": "Last frame of the exported animation; implies export_animations. Defaults to the scene range. Rejected for STL and PLY."},
                    "max_texture_edge": {"type": "integer", "minimum": 1, "maximum": 16384, "description": "glTF only: textures longer than this are scaled down to it, aspect kept (colour in linear light with its alpha, normal maps renormalised; a lossy WebP is re-encoded losslessly and may grow); the scene's images are untouched."},
                    "budget": {
                        "type": "object",
                        "properties": {
                            "triangles": {"type": "integer"}, "primitives": {"type": "integer"}, "materials": {"type": "integer"}, "textures": {"type": "integer"},
                            "max_texture_edge": {"type": "integer"}, "texture_bytes": {"type": "integer"}, "total_bytes": {"type": "integer"}
                        },
                        "additionalProperties": false,
                        "description": "glTF only: the most the export may have, as the result's gltf fields. Over any limit it is refused with details.violations (limit, max, actual, top contributors) and nothing is written."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            result_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "format": {"type": "string"},
                    "bytes": {"type": "integer"},
                    "warnings": {"type": "array", "items": {"type": "string"}},
                    "objects": {"type": "array", "items": {"type": "string"}, "description": "Objects written to the file."},
                    "apply_modifiers": {"type": "boolean"},
                    "gltf": {
                        "type": "object",
                        "description": ".glb/.gltf only: what the written file makes a renderer draw and hold, measured from it.",
                        "properties": {
                            "triangles": {"type": "integer", "description": "Triangles drawn: triangle, strip and fan primitives per mesh instance in the default scene; lines and points excluded."},
                            "unique_triangles": {"type": "integer", "description": "The same, counted once per mesh."},
                            "primitives": {"type": "integer", "description": "Primitives drawn per mesh instance: a draw-call proxy."},
                            "materials": {"type": "integer"},
                            "textures": {"type": "integer", "description": "Distinct images materials sample (an extension's image, e.g. KTX2, over its fallback)."},
                            "max_texture_edge": {"type": "integer", "description": "Longest side of those images, in pixels."},
                            "texture_bytes": {"type": "integer", "description": "Estimated resident GPU bytes of those images: PNG, JPEG and WebP as RGBA8 (4 bytes a texel) with full mip chains; KTX2 by its format and level count (Basis as BC7/ASTC 4x4, an unrecognised format as RGBA8)."},
                            "extensions_required": {"type": "array", "items": {"type": "string"}},
                            "total_bytes": {"type": "integer", "description": "What a loader fetches: the .glb, or the .gltf with every buffer and image file it references (a missing one fails the export)."}
                        },
                        "required": ["triangles", "unique_triangles", "primitives", "materials", "textures", "max_texture_edge", "texture_bytes", "extensions_required", "total_bytes"],
                        "additionalProperties": false
                    },
                    "elapsed_ms": {"type": "number"}
                },
                "required": ["path", "format", "bytes", "objects", "elapsed_ms"],
                "additionalProperties": false
            }),
            examples: vec![
                CommandExample {
                    params: json!({"path": "/tmp/export/hero.glb", "format": "GLB", "objects": ["Hero"], "export_animations": true}),
                    note: "Export one animated character as binary glTF".into()
                },
                CommandExample {
                    params: json!({"path": "/tmp/export/prop.ply", "format": "PLY", "selected_only": true}),
                    note: "Export the selection as PLY".into()
                },
                CommandExample {
                    params: json!({"path": "/tmp/export/walk.abc", "selected_only": true, "frame_start": 1, "frame_end": 24}),
                    note: "Export the selection's first 24 frames as Alembic".into()
                },
                CommandExample {
                    params: json!({"path": "/tmp/export/set.usda", "objects": ["Floor", "Wall"]}),
                    note: "Export two objects as ASCII USD".into()
                },
                CommandExample {
                    params: json!({"path": "/tmp/export/set.usdc", "objects": ["Floor", "Wall"]}),
                    note: "Export two objects as binary USD".into()
                }
            ],
            mutating: false,
            scene_write: crate::schema::SceneWrite::Never,
            returns_image: false,
            plane: CommandPlane::Scene,
        },
    ]
}

pub fn glb() -> CommandSpec {
    let vec3 = json!({"type":"array","items":{"type":"number"},"minItems":3,"maxItems":3});
    CommandSpec {
        name: "export.glb".into(),
        category: "export".into(),
        summary: "Atomically export a native GLB and measure its triangle meshes.".into(),
        description: "Current frame, Y-up, without animation. Keeps supported armature skins and shape keys. Counts triangle mesh nodes, emitted POSITION vertices (including seam splits), zero-area triangles and geometric edges with incidence other than two (including boundaries, welded by exact position per node). In script.run set root; MCP: ba_exec with command and params.".into(),
        side_effects: "Publishes one .glb after successful QA. Participates in script rollback and snapshot restore.".into(),
        cost_hint: "Linear in exported geometry and embedded assets.".into(),
        params_schema: json!({"type":"object","properties":{
            "path":{"type":"string","minLength":1,"description":"Destination .glb file path."},
            "objects":{"type":"array","minItems":1,"items":{"type":"string","minLength":1},"description":"Exact names; omit for the whole scene."},
            "selected_only":{"type":"boolean","default":false},
            "apply_modifiers":{"type":"boolean","default":true}
        },"required":["path"],"additionalProperties":false}),
        result_schema: json!({"type":"object","properties":{
            "path":{"type":"string"},"bytes":{"type":"integer"},"objects":{"type":"integer"},
            "vertices":{"type":"integer"},"triangles":{"type":"integer"},
            "degenerate_tris":{"type":"integer"},"non_manifold_edges":{"type":"integer"},
            "warnings":{"type":"array","items":{"type":"string"}},
            "bounds_yup":{"type":"object","properties":{"min":vec3,"max":vec3,"size":vec3},"required":["min","max","size"]}
        },"required":["path","bytes","objects","vertices","triangles","bounds_yup","degenerate_tris","non_manifold_edges"],"additionalProperties":false}),
        examples: vec![CommandExample{params:json!({"path":"hero.glb","objects":["Hero"]}),note:"Export a single mesh and inspect its topology.".into()}],
        mutating: false,
        scene_write: crate::schema::SceneWrite::Never,
        returns_image: false,
        plane: CommandPlane::Scene
    }
}
