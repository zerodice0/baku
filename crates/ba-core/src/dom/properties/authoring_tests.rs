use super::*;
use crate::dom::{Kind, ResetSpec};

fn factory() -> Result<NativeEngine> {
    NativeEngine::from_bytes(
        &ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?,
    )
}

fn reopen(engine: &NativeEngine) -> Result<NativeEngine> {
    NativeEngine::from_bytes(engine.document().as_bytes())
}

#[test]
fn render_api_node_storage_updates_defaults_without_replacing_the_record() -> Result<()> {
    use crate::dom::StorageField;

    let mut engine = factory()?;
    let tree = engine.create_node_group("Storage Audit", "ShaderNodeTree")?;
    let node = engine.create_node(tree, "ShaderNodeTexImage", "Sequence")?;
    let stock = engine
        .value(node)?
        .follow("storage")
        .expect("stock image storage");
    let stock_matrix = stock.floats::<16>("base.tex_mapping.mat");
    let old = stock.old();

    engine.set_node_storage(
        node,
        "NodeTexImage",
        &[
            StorageField::Int("iuser.frames", 37),
            StorageField::Floats("base.tex_mapping.size", &[2., 3., 4.]),
        ],
    )?;
    let err = engine
        .set_node_storage(node, "NodeTexNoise", &[])
        .unwrap_err();
    assert!(err.message.contains("found NodeTexImage"));

    let saved = reopen(&engine)?;
    let tree = saved.find(Kind::ShaderNodeTree, "Storage Audit")?;
    let node = saved.collection_items(tree, "nodes")?[0];
    let storage = saved
        .value(node)?
        .follow("storage")
        .expect("saved image storage");
    assert_eq!(storage.old(), old);
    assert_eq!(storage.int("iuser.frames"), 37);
    assert_eq!(storage.floats::<3>("base.tex_mapping.size"), [2., 3., 4.]);
    assert_eq!(storage.floats::<16>("base.tex_mapping.mat"), stock_matrix);
    Ok(())
}

#[test]
fn render_api_light_subtypes_save_and_animate() -> Result<()> {
    let mut e = factory()?;
    let point = e.create(Kind::Light, "Point Audit")?;
    let sun = e.create(Kind::Light, "Sun Audit")?;
    e.set_json(sun, "type", json!("SUN"))?;
    e.set_json(point, "cutoff_distance", json!(20.))?;
    e.set_json(point, "use_custom_distance", json!(true))?;
    e.set_json(sun, "shadow_cascade_count", json!(3))?;
    e.keyframe_insert(point, "cutoff_distance", -1, Some(5.))?;
    assert!(e.get_json(point, "shadow_cascade_count").is_err());
    let saved = reopen(&e)?;
    let point = saved.find(Kind::Light, "Point Audit")?;
    let sun = saved.find(Kind::Light, "Sun Audit")?;
    assert_eq!(saved.get_json(point, "cutoff_distance")?, json!(20.));
    assert_eq!(saved.get_json(point, "use_custom_distance")?, json!(true));
    assert_eq!(saved.get_json(sun, "shadow_cascade_count")?, json!(3));
    assert!(saved.ptr(point, "animation_data")?.is_some());
    Ok(())
}

#[test]
fn render_api_material_shadow_and_line_settings_persist() -> Result<()> {
    let mut e = factory()?;
    let material = e.create(Kind::Material, "Contour")?;
    e.set_json(material, "line_priority", json!(4))?;
    e.set_json(material, "line_color", json!([0.25, 0.5, 1.0, 1.0]))?;
    e.set_json(material, "use_transparent_shadow", json!(false))?;
    let saved = reopen(&e)?;
    let material = saved.find(Kind::Material, "Contour")?;
    assert_eq!(saved.get_json(material, "line_priority")?, json!(4));
    assert_eq!(
        saved.get_json(material, "line_color")?,
        json!([0.25, 0.5, 1.0, 1.0])
    );
    assert_eq!(
        saved.get_json(material, "use_transparent_shadow")?,
        json!(false)
    );
    assert_eq!(saved.value(material)?.int("blend_shadow"), 1);
    Ok(())
}

#[test]
fn render_api_collection_flags_do_not_clobber_each_other() -> Result<()> {
    let mut e = factory()?;
    let collection = e.create(Kind::Collection, "Unselectable")?;
    e.set_json(collection, "hide_select", json!(true))?;
    e.set_json(collection, "color_tag", json!("COLOR_04"))?;
    e.set_json(collection, "hide_render", json!(true))?;
    let saved = reopen(&e)?;
    let c = saved.find(Kind::Collection, "Unselectable")?;
    assert_eq!(saved.get_json(c, "hide_select")?, json!(true));
    assert_eq!(saved.get_json(c, "hide_render")?, json!(true));
    assert_eq!(saved.get_json(c, "color_tag")?, json!("COLOR_04"));
    Ok(())
}

#[test]
fn render_api_scene_preview_and_view_records_persist() -> Result<()> {
    let mut e = factory()?;
    let scene = e.active_scene()?;
    e.set_json(scene, "use_preview_range", json!(true))?;
    e.set_json(scene, "frame_preview_start", json!(100))?;
    e.set_json(scene, "frame_preview_end", json!(80))?;
    e.set_json(scene, "render.motion_blur_shutter", json!(0.75))?;
    e.set_json(scene, "render.views_format", json!("MULTIVIEW"))?;
    let first = e.add_render_view(scene, "Panorama")?;
    let second = e.add_render_view(scene, "Panorama")?;
    assert_eq!(e.get_json(second, "name")?, json!("Panorama.001"));
    e.set_json(second, "file_suffix", json!("_P"))?;
    e.remove_render_view(scene, first)?;
    let saved = reopen(&e)?;
    let scene = saved.active_scene()?;
    assert_eq!(saved.get_json(scene, "frame_preview_start")?, json!(80));
    assert_eq!(saved.get_json(scene, "frame_preview_end")?, json!(80));
    assert_eq!(
        saved.get_json(scene, "render.motion_blur_shutter")?,
        json!(0.75)
    );
    let views = saved.collection_items(scene, "render.views")?;
    let last = *views.last().unwrap();
    assert_eq!(saved.get_json(last, "name")?, json!("Panorama.001"));
    assert_eq!(saved.get_json(last, "camera_suffix")?, json!("_P"));
    Ok(())
}

#[test]
fn render_api_view_layer_material_and_flags_are_independent() -> Result<()> {
    let mut e = factory()?;
    let layer = e.view_layer()?;
    let material = e.create(Kind::Material, "Override Audit")?;
    e.set_ptr(layer, "material_override", Some(material))?;
    e.set_json(layer, "samples", json!(16))?;
    e.set_json(layer, "use_grease_pencil", json!(false))?;
    let saved = reopen(&e)?;
    let layer = saved.view_layer()?;
    assert_eq!(
        saved.ptr(layer, "material_override")?,
        Some(saved.find(Kind::Material, "Override Audit")?)
    );
    assert_eq!(saved.get_json(layer, "samples")?, json!(16));
    assert_eq!(saved.get_json(layer, "use_grease_pencil")?, json!(false));
    Ok(())
}

#[test]
fn render_api_node_group_description_survives_replacement() -> Result<()> {
    let mut e = factory()?;
    let tree = e.create_node_group("Paint Graph", "ShaderNodeTree")?;
    e.set_json(tree, "description", json!("temp"))?;
    e.set_json(tree, "description", json!("Uses linear RGB"))?;
    let node = e.create_node(tree, "ShaderNodeRGB", "Source")?;
    e.create_output_socket(node, "NodeSocketColor", "Color", "Color")?;
    e.set_json(node, "height", json!(123.))?;
    e.set_json(tree, "color_tag", json!("SHADER"))?;
    let mut saved = reopen(&e)?;
    let tree = saved.find(Kind::ShaderNodeTree, "Paint Graph")?;
    assert_eq!(
        saved.get_json(tree, "description")?,
        json!("Uses linear RGB")
    );
    let node = saved.collection_items(tree, "nodes")?[0];
    let out = saved.collection_items(node, "outputs")?[0];
    assert_eq!(saved.get_json(node, "height")?, json!(123.));
    assert_eq!(saved.get_json(node, "color_tag")?, json!("INPUT"));
    assert_eq!(saved.get_json(out, "is_icon_visible")?, json!(true));
    assert_eq!(saved.get_json(tree, "color_tag")?, json!("SHADER"));
    saved.set_json(tree, "description", json!(""))?;
    assert_eq!(saved.get_json(tree, "description")?, json!(""));
    Ok(())
}

#[test]
fn render_api_modifier_base_flags_and_subtype_storage() -> Result<()> {
    let mut e = factory()?;
    let mesh = e.create(Kind::Mesh, "Modifier Mesh")?;
    let object = e.create_object("Modifier Owner", Some(mesh))?;
    let bevel = e.create_modifier(object, "BEVEL", "Bevel")?;
    let mirror = e.create_modifier(object, "MIRROR", "Mirror")?;
    e.set_json(bevel, "is_active", json!(true))?;
    e.set_json(bevel, "show_in_editmode", json!(true))?;
    e.set_json(mirror, "mirror_offset_v", json!(0.25))?;
    assert_eq!(e.get_json(mirror, "is_active")?, json!(false));
    e.set_json(bevel, "use_pin_to_last", json!(true))?;
    assert_eq!(e.modifiers(object)?, vec![mirror, bevel]);
    let saved = reopen(&e)?;
    let object = saved.find(Kind::Object, "Modifier Owner")?;
    let mirror = saved.find_modifier(object, "Mirror")?;
    let bevel = saved.find_modifier(object, "Bevel")?;
    assert_eq!(saved.modifiers(object)?, vec![mirror, bevel]);
    assert_eq!(saved.get_json(mirror, "mirror_offset_v")?, json!(0.25));
    assert_eq!(saved.get_json(bevel, "show_in_editmode")?, json!(true));
    Ok(())
}

#[test]
fn render_api_texture_subtype_flip_axis_does_not_leak() -> Result<()> {
    let mut e = factory()?;
    let texture = e.create(Kind::Texture, "Audit Gradient")?;
    e.edit(|edit| edit.int(texture.key, "type", 5))?;
    e.set_json(texture, "use_flip_axis", json!("VERTICAL"))?;
    let image_texture = e.create(Kind::Texture, "Audit Image Texture")?;
    e.edit(|edit| edit.int(image_texture.key, "type", 8))?;
    e.set_json(image_texture, "use_flip_axis", json!(true))?;
    assert_eq!(e.get_json(image_texture, "use_flip_axis")?, json!(true));
    assert!(e.get_json(texture, "filter_size").is_err());
    let saved = reopen(&e)?;
    let texture = saved.find(Kind::Texture, "Audit Gradient")?;
    let image_texture = saved.find(Kind::Texture, "Audit Image Texture")?;
    assert_eq!(saved.get_json(texture, "use_flip_axis")?, json!("VERTICAL"));
    assert_eq!(saved.get_json(image_texture, "use_flip_axis")?, json!(true));
    Ok(())
}

#[test]
fn render_api_grease_pencil_modifier_stores_filter_flags() -> Result<()> {
    let mut e = factory()?;
    let data = e.create(Kind::GreasePencil, "Audit Drawing")?;
    let object = e.create_object("Audit Grease Pencil", Some(data))?;
    let modifier = e.create_modifier(object, "GREASE_PENCIL_NOISE", "Noise")?;
    e.set_json(modifier, "layer_pass_filter", json!(6))?;
    e.set_json(modifier, "tree_node_filter", json!("Ink"))?;
    e.set_json(modifier, "use_layer_pass_filter", json!(true))?;
    e.set_json(modifier, "open_influence_panel", json!(true))?;
    let saved = reopen(&e)?;
    let object = saved.find(Kind::Object, "Audit Grease Pencil")?;
    let modifier = saved.find_modifier(object, "Noise")?;
    assert_eq!(saved.get_json(modifier, "layer_pass_filter")?, json!(6));
    assert_eq!(saved.get_json(modifier, "tree_node_filter")?, json!("Ink"));
    assert_eq!(
        saved.get_json(modifier, "use_layer_pass_filter")?,
        json!(true)
    );
    assert_eq!(
        saved.get_json(modifier, "open_influence_panel")?,
        json!(true)
    );
    Ok(())
}

#[test]
fn render_api_dash_segments_are_editable_and_animatable_without_replacing_the_array() -> Result<()>
{
    let mut e = factory()?;
    let drawing = e.create(Kind::GreasePencil, "Segment Drawing")?;
    let object = e.create_object("Segment Owner", Some(drawing))?;
    let modifier = e.add_object_modifier(object, "GREASE_PENCIL_DASH", Some("Dashes"))?;
    let segment = e.collection_items(modifier, "segments")?[0];
    assert_eq!(e.get_json(segment, "dash")?, json!(2));
    e.set_json(segment, "name", json!("Long"))?;
    e.set_json(segment, "dash", json!(7))?;
    e.keyframe_insert(segment, "dash", -1, Some(1.0))?;
    let saved = reopen(&e)?;
    let object = saved.find(Kind::Object, "Segment Owner")?;
    let modifier = saved.find_modifier(object, "Dashes")?;
    let segment = saved.collection_items(modifier, "segments")?[0];
    assert_eq!(saved.get_json(segment, "name")?, json!("Long"));
    assert_eq!(saved.get_json(segment, "dash")?, json!(7));
    assert!(saved.ptr(object, "animation_data")?.is_some());
    Ok(())
}

#[test]
fn render_api_particle_instance_points_into_the_emitter_stack() -> Result<()> {
    let mut e = factory()?;
    let mesh = e.create(Kind::Mesh, "Particle Base")?;
    let owner = e.create_object("Instance", Some(mesh))?;
    let emitter = e.create_object("Emitter", Some(mesh))?;
    let other = e.create_object("Other Emitter", Some(mesh))?;
    e.create_modifier(emitter, "PARTICLE_SYSTEM", "First")?;
    e.create_modifier(emitter, "PARTICLE_SYSTEM", "Second")?;
    e.create_modifier(other, "PARTICLE_SYSTEM", "Wrong")?;
    let instance = e.create_modifier(owner, "PARTICLE_INSTANCE", "Instance")?;
    e.set_ptr(instance, "object", Some(emitter))?;
    let second = e.collection_items(emitter, "particle_systems")?[1];
    e.set_ptr(instance, "particle_system", Some(second))?;
    let wrong = e.collection_items(other, "particle_systems")?[0];
    assert!(e.set_ptr(instance, "particle_system", Some(wrong)).is_err());
    let saved = reopen(&e)?;
    let owner = saved.find(Kind::Object, "Instance")?;
    let emitter = saved.find(Kind::Object, "Emitter")?;
    let instance = saved.find_modifier(owner, "Instance")?;
    assert_eq!(
        saved.ptr(instance, "particle_system")?,
        Some(saved.collection_items(emitter, "particle_systems")?[1])
    );
    Ok(())
}

#[test]
fn render_api_particle_settings_active_texture_and_line_components() -> Result<()> {
    let mut e = factory()?;
    let settings = e.create(Kind::ParticleSettings, "Particle Audit")?;
    let texture = e.create(Kind::Texture, "Active Audit")?;
    e.set_ptr(settings, "active_texture", Some(texture))?;
    e.set_json(settings, "line_length_head", json!(2.5))?;
    e.set_json(settings, "line_length_tail", json!(1.5))?;
    e.set_json(settings, "apply_guide_to_children", json!(true))?;
    e.keyframe_insert(settings, "line_length_head", -1, Some(5.))?;
    let mut saved = reopen(&e)?;
    let settings = saved.find(Kind::ParticleSettings, "Particle Audit")?;
    assert_eq!(saved.get_json(settings, "line_length_head")?, json!(2.5));
    assert_eq!(saved.get_json(settings, "line_length_tail")?, json!(1.5));
    assert_eq!(
        saved.get_json(settings, "apply_guide_to_children")?,
        json!(true)
    );
    assert_eq!(
        saved.ptr(settings, "active_texture")?,
        Some(saved.find(Kind::Texture, "Active Audit")?)
    );
    saved.set_ptr(settings, "active_texture", None)?;
    assert_eq!(saved.ptr(settings, "active_texture")?, None);
    Ok(())
}
