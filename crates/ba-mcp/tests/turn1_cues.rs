//! What a direct MCP client sees first (the instructions and the slim `--no-output-schema`
//! tools/list) carries the turn-1 cues: the primer's recipes, script_run's fs methods and the
//! parameter titles that become descriptions in inputSchema.

use ba_mcp::server::instructions;
use ba_mcp::tools::input_schema;
use ba_spec::SpecRegistry;

#[test]
fn the_instructions_carry_the_primer_recipes() {
    let text = instructions();
    for cue in [
        "fs.read, fs.write, fs.list",
        "One round = one script_run",
        "program_run: Blood 0.0.28",
        "One round = one program_run against the warm session's NativeEngine",
        "A job holds its session; work in another",
        "background:true is refused",
        "{code,fix_hint,retryable,details}",
        "Check details.rolled_back",
        "Blender 5.3 itself",
        "Actions, slots, keys",
        "render_contact_sheet",
        r#"Before Cycles, check geometry/motion with preset:"workbench" or render_contact_sheet"#,
        "Cuts/audio/MP4: ba edit; GPU pool: ba worker (topics edit, farm).",
        "render_sequence",
        "new name each round",
        "existing paths are refused",
        r#"save:"//take01.blend",preview:{reference:"//target.png"}"#,
        "post.preview.reference.guide",
        r#"attach:"none""#,
        "module_paths=[dir]",
        "m.row(i), m.col(i)",
        "im.pixels.foreach_get(px)",
        "ba.image.save({image:im.name,path})",
        "camera_fit {reference:target, render:lastPng, apply:true}",
        "ba.camera.fit({reference:target, render:lastPng, apply:true})",
        "Native v2 extensions: ba ext native-list / ext.v2.call.",
        r#"Turn 1: Search extensions first; reuse matches. ba_describe {topic:"extensions",query} → ba.extensions.use"#,
    ] {
        assert!(text.contains(cue), "instructions lost {cue:?}");
    }
}

#[test]
fn the_listed_schemas_describe_script_run_program_run_and_camera_fit() {
    let registry = SpecRegistry::load_all();
    let script = input_schema(registry.get("script.run").expect("script.run"));
    assert!(
        script["properties"]["module_paths"]["description"]
            .as_str()
            .is_some_and(|d| d.contains("[root]")),
        "{script}"
    );
    let program = input_schema(registry.get("program.run").expect("program.run"));
    let code = &program["properties"]["code"];
    assert!(
        code["description"]
            .as_str()
            .is_some_and(|d| d.contains("Blood 0.0.28")),
        "{program}"
    );
    assert_eq!(code["minLength"], 1, "{program}");
    let fit = input_schema(registry.get("camera.fit").expect("camera.fit"));
    for key in ["points", "reference"] {
        assert!(
            fit["properties"][key]["description"].is_string(),
            "camera_fit {key} has no description: {fit}"
        );
    }
}
