// SPDX-FileCopyrightText: Blender Authors
// SPDX-License-Identifier: GPL-2.0-or-later

use super::{Blend, Result};
use std::sync::LazyLock;

/// Blender's bundled startup templates: display name, identifier, and icon.
pub const APP_TEMPLATES: &[(&str, &str, &str)] = &[
    ("General", "", "FILE_NEW"),
    ("2D Animation", "2D_Animation", "GREASEPENCIL_LAYER_GROUP"),
    ("Sculpting", "Sculpting", "SCULPTMODE_HLT"),
    ("Storyboarding", "Storyboarding", "GREASEPENCIL"),
    ("VFX", "VFX", "TRACKER"),
    ("Video Editing", "Video_Editing", "SEQUENCE"),
];

struct Startup {
    packed: &'static [u8],
    indexed: LazyLock<Result<Blend<'static>>>,
}

// Saved by Blender 5.3.1 with --factory-startup, wm.read_factory_settings
// (app_template/name, use_empty) and wm.save_as_mainfile(compress=True, copy=True).
macro_rules! startup {
    ($name:literal) => {{
        const PACKED: &[u8] = include_bytes!(concat!("startup/", $name, ".blend"));
        static ASSET: Startup = Startup {
            packed: PACKED,
            indexed: LazyLock::new(|| Ok(Blend::parse(PACKED)?)),
        };
        &ASSET
    }};
}

fn asset(template: &str, empty: bool) -> Option<&'static Startup> {
    Some(match (template, empty) {
        ("", false) => startup!("General"),
        ("", true) => startup!("General-empty"),
        ("2D_Animation", false) => startup!("2D_Animation"),
        ("2D_Animation", true) => startup!("2D_Animation-empty"),
        ("Sculpting", false) => startup!("Sculpting"),
        ("Sculpting", true) => startup!("Sculpting-empty"),
        ("Storyboarding", false) => startup!("Storyboarding"),
        ("Storyboarding", true) => startup!("Storyboarding-empty"),
        ("VFX", false) => startup!("VFX"),
        ("VFX", true) => startup!("VFX-empty"),
        ("Video_Editing", false) => startup!("Video_Editing"),
        ("Video_Editing", true) => startup!("Video_Editing-empty"),
        _ => return None,
    })
}

pub(super) fn packed(template: &str, empty: bool) -> Option<&'static [u8]> {
    asset(template, empty).map(|asset| asset.packed)
}

pub(super) fn indexed(template: &str, empty: bool) -> Result<Blend<'static>> {
    // Unknown templates fall back to General (Blender warns, but still opens it).
    let asset = asset(template, empty).unwrap_or_else(|| asset("", empty).unwrap());
    asset.indexed.as_ref().map(Blend::clone_shared).map_err(Clone::clone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::NativeEngine;

    #[test]
    fn blender_general_startup_layout_and_selection() -> Result<()> {
        let engine = NativeEngine::init_default(false)?;
        let doc = engine.document();
        assert_eq!(doc.ids("WS").count(), 11);
        let workspace = engine.screen_workspace(None).unwrap();
        assert_eq!(engine.value(workspace)?.id_name(), "Layout");
        let areas = engine.collection_items(engine.screen_active(None).unwrap(), "areas")?;
        let mut kinds = areas.into_iter().map(|area| engine.screen_space_type(area, false))
            .collect::<Result<Vec<_>>>()?;
        kinds.sort_unstable();
        assert_eq!(kinds, ["DOPESHEET_EDITOR", "OUTLINER", "PROPERTIES", "VIEW_3D"]);
        assert_eq!(doc.objects().count(), 3);
        assert_eq!(engine.value(engine.active_object().unwrap())?.id_name(), "Cube");
        Ok(())
    }

    #[test]
    fn blender_startup_without_ui_keeps_the_active_window_layout() -> Result<()> {
        let mut engine = NativeEngine::init_default(false)?;
        let screen = engine.screen_active(None).unwrap();
        let area = engine.collection_items(screen, "areas")?.into_iter()
            .find(|&area| engine.screen_space_type(area, false).is_ok_and(|kind| kind == "VIEW_3D"))
            .unwrap();
        engine.screen_set_space(area, engine.active_scene()?, "TEXT_EDITOR", false, false)?;
        engine.file_open_factory_startup("", false, false)?;
        let window = engine.screen_window().unwrap();
        let screen = engine.screen_active(Some(window)).unwrap();
        assert_eq!(engine.value(screen)?.id_name(), "Layout");
        let areas = engine.collection_items(screen, "areas")?;
        assert!(areas.into_iter().any(|area| engine.screen_space_type(area, false).is_ok_and(|kind| kind == "TEXT_EDITOR")));
        assert_eq!(engine.document().objects().count(), 3);
        Ok(())
    }

    #[test]
    fn blender_file_without_ui_keeps_a_reopened_screen() -> Result<()> {
        let dir=tempfile::tempdir()?;
        let incoming=dir.path().join("incoming.blend");
        std::fs::write(&incoming,packed("",true).unwrap())?;
        let saved=dir.path().join("layout.blend");
        let mut engine=NativeEngine::init_default(false)?;
        let screen=engine.screen_active(None).unwrap();
        let area=engine.collection_items(screen,"areas")?.into_iter()
            .find(|&area|engine.screen_space_type(area,false).is_ok_and(|kind|kind=="VIEW_3D"))
            .unwrap();
        engine.screen_set_space(area,engine.active_scene()?,"TEXT_EDITOR",false,false)?;
        engine.file_save(&saved,false,true)?;
        engine.file_open(&saved)?;
        engine.file_open_with_layout(&incoming,false,false)?;
        let screen=engine.screen_active(None).unwrap();
        let areas=engine.collection_items(screen,"areas")?;
        assert!(areas.into_iter().any(|area|engine.screen_space_type(area,false).is_ok_and(|kind|kind=="TEXT_EDITOR")));
        assert_eq!(engine.document().objects().count(),0);
        Ok(())
    }

    #[test]
    fn blender_builtin_empty_startup_preserves_template_layout() -> Result<()> {
        let mut engine = NativeEngine::init_default(false)?;
        for (template, workspace, workspaces, objects) in [
            ("", "Layout", 11, 0),
            ("2D_Animation", "2D Animation", 2, 0),
            ("Sculpting", "Sculpting", 2, 1),
            ("Storyboarding", "Storyboarding", 2, 0),
            ("VFX", "Motion Tracking", 4, 0),
            ("Video_Editing", "Video Editing", 3, 0),
        ] {
            engine.file_open_factory_startup(template, true, true)?;
            assert_eq!(engine.document().ids("WS").count(), workspaces, "{template}");
            assert_eq!(engine.document().objects().count(), objects, "{template}");
            assert_eq!(engine.value(engine.screen_workspace(None).unwrap())?.id_name(), workspace);
        }
        Ok(())
    }
}
