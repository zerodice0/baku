use crate::dom::{Handle,Key,Kind,NativeEngine,Result,ShimError,media::ImagePixels,
    screen_session::{ScreenEditorOptions,ScreenEditorRequest,ScreenEditorRequestKind},shader_nodes::write_curve_points};

const IMAGE_SPACE: i64 = 6;
const PREVIOUS_SPACE: i64 = 1 << 15;
const FULL_WINDOW: i64 = 1 << 16;

impl NativeEngine {
    pub fn render_shutter_preset(&mut self, scene: Handle, shape: &str) -> Result<()> {
        const PREFIX: &str = "r.mblur_shutter_curve.";
        let value = self.value(scene)?;
        let x_min = value.float("r.mblur_shutter_curve.clipr.xmin");
        let x_max = value.float("r.mblur_shutter_curve.clipr.xmax");
        let y_min = value.float("r.mblur_shutter_curve.clipr.ymin");
        let y_max = value.float("r.mblur_shutter_curve.clipr.ymax");
        let line = [[x_min, y_max], [x_max, y_min]];
        let (preset, vector, half): (i64, bool, &[[f32; 2]]) = match shape {
            "LINE" => (0, true, &line),
            "SHARP" => (1, true, &[[0., 1.], [0.25, 0.5625], [0.5, 0.25], [0.75, 0.0625], [1., 0.]]),
            "SMOOTH" => (2, false, &[[0., 1.], [0.12, 0.96], [0.25, 0.84], [0.42, 0.62], [0.58, 0.38], [0.75, 0.16], [0.88, 0.04], [1., 0.]]),
            "MAX" => (3, false, &[[0., 1.], [1., 1.]]),
            "ROUND" => (5, false, &[[0., 1.], [0.5, 0.866], [0.6765, 0.7364], [0.8582, 0.5133], [0.967, 0.2547], [1., 0.]]),
            "ROOT" => (6, true, &[[0., 1.], [0.25, 0.866], [0.5, 0.707], [0.75, 0.5], [0.9375, 0.25], [1., 0.]]),
            _ => return Err(ShimError::value(format!("unknown shutter curve shape {shape}"))),
        };
        let defaults = value.field("r.mblur_shutter_curve.cm").and_then(|cm| cm.at(0))
            .map_or(0, |curve| curve.int("default_handle_type") as i16);
        let flag = value.int("r.mblur_shutter_curve.flag") & !16;
        let timestamp = value.int("r.mblur_shutter_curve.changed_timestamp").saturating_add(1);
        let last = half.len() - 1;
        let point = |i: usize, positive: bool| {
            let [x, y] = half[i];
            let handle = if vector && (i == 0 || i == last) { (defaults & !4) | 2 } else { defaults };
            (if positive { 0.5 + x * 0.5 } else { (1. - x) * 0.5 }, y, handle)
        };
        let points = (1..=last).rev().map(|i| point(i, false))
            .chain((0..=last).map(|i| point(i, true))).collect::<Vec<_>>();
        self.writable(scene)?;
        self.edit(|edit| {
            write_curve_points(edit, scene.key, PREFIX, &[points], None)?;
            edit.int(scene.key, "r.mblur_shutter_curve.flag", flag)?;
            edit.int(scene.key, "r.mblur_shutter_curve.preset", preset)?;
            edit.int(scene.key, "r.mblur_shutter_curve.changed_timestamp", timestamp)
        })
    }

    pub fn render_result_image(&mut self) -> Result<Handle> {
        if let Some(image) = self.items(Kind::Image).into_iter().find(|&image| {
            self.value(image).is_ok_and(|value| value.int("source") == 5 && value.int("type") == 4)
        }) {
            return Ok(image);
        }
        self.image_editor_new_render_result()
    }

    pub fn store_render_result_shared(&mut self, pixels: std::sync::Arc<ImagePixels>) -> Result<()> {
        let image = self.render_result_image()?;
        self.apidata_store_render_pixels(image, pixels);
        Ok(())
    }

    pub fn render_view_screen(&self) -> Option<Handle> {
        let screen = self.document().ids("GLOB").next()?.ptr("curscreen");
        self.handle(Key::id(screen)).ok()
    }

    pub fn render_view_show(&mut self, window: Option<Handle>, screen: Handle, preferred: Option<Handle>) -> Result<bool> {
        let window = window.or_else(|| self.screen_window());
        if let Some(window) = window
            && self.screen_active(Some(window)).and_then(|screen| self.value(screen).ok())
                .is_some_and(|screen| screen.int("temp") != 0)
        {
            return Ok(self.request_screen_editor(ScreenEditorRequest {
                kind:ScreenEditorRequestKind::Editor,
                name:format!("wm.window_lower:{}",window.token()),
                position:None,area:None,options:ScreenEditorOptions::None,
            }));
        }
        let mode = self.with_user_preferences(|u| Ok(u.int(u.root(),"render_display_type").unwrap_or(3)))?;
        if mode == 0 { return Ok(false); }
        let sc = self.value(screen)?;
        let areas = || sc.list("areabase");
        let shown = areas().find(|area| {
            area.int("spacetype") == IMAGE_SPACE
                && area.follow("spacedata.first").and_then(|space| space.follow("image"))
                    .is_some_and(|image| image.int("type") == 4 && image.int("source") == 5)
        }).map(|area| area.old());
        if let Some(shown) = shown {
            let area = self.handle(Key::data(screen.old(), shown))?;
            return self.render_view_cancel(window,area);
        }
        if mode == 3 {
            let Some(window) = window else { return Ok(false); };
            let manager = self.handle(Key::id(window.owner()))?;
            let scene = self.value(window)?.ptr("scene");
            let existing = self.screen_windows(manager)?.into_iter().find(|&candidate| {
                self.value(candidate).is_ok_and(|w| w.ptr("scene") == scene)
                    && self.screen_active(Some(candidate)).and_then(|s| self.value(s).ok()).is_some_and(|sc| {
                        sc.int("temp") != 0 && sc.list("areabase").any(|area| {
                            area.follow("spacedata.first").and_then(|space| space.follow("image"))
                                .is_some_and(|image| image.int("type") == 4 && image.int("source") == 5)
                        })
                    })
            });
            if let Some(existing) = existing {
                return Ok(self.request_screen_editor(ScreenEditorRequest {
                    kind:ScreenEditorRequestKind::Editor,
                    name:format!("wm.window_focus:{}",existing.token()),
                    position:None,area:None,options:ScreenEditorOptions::None,
                }));
            }
            return self.transaction(|engine| {
                let (_,area) = engine.screen_open_editor_window(window,"IMAGE_EDITOR")?;
                let record = engine.value(area)?;
                let space = Key::data(area.owner(),record.ptr("spacedata.first"));
                let image = engine.render_result_image()?;
                engine.edit_view_state(|edit| {
                    edit.ptr(space,"image",image.old())?;
                    edit.int(space,"mode",0)
                })?;
                Ok(true)
            });
        }
        if mode == 1 && sc.int("state") == 0 {
            let Some(window) = window else { return Ok(false); };
            let chosen = preferred.filter(|area| area.owner() == screen.old()).or_else(|| {
                areas().max_by_key(|area| area.int("winx")*area.int("winy")).and_then(|area| {
                    self.handle(Key::data(screen.old(),area.old())).ok()
                })
            });
            let Some(chosen) = chosen else { return Ok(false); };
            return self.transaction(|engine| {
                if !engine.screen_full_area(window,Some(chosen),1,false)? { return Ok(false); }
                let screen = engine.screen_active(Some(window)).ok_or_else(|| ShimError::missing("maximized screen"))?;
                let record = engine.value(screen)?.list("areabase").next().ok_or_else(|| ShimError::missing("maximized area"))?;
                let area = engine.handle(Key::data(screen.old(),record.old()))?;
                let was_image = record.int("spacetype") == IMAGE_SPACE;
                if !was_image {
                    let scene = engine.active_scene()?;
                    engine.screen_set_space(area,scene,"IMAGE_EDITOR",false,false)?;
                }
                let space = Key::data(screen.old(),engine.value(area)?.ptr("spacedata.first"));
                let flags = engine.value(engine.handle(space)?)?.int("flag");
                let image = engine.render_result_image()?;
                engine.edit_view_state(|edit| {
                    edit.ptr(space,"image",image.old())?;
                    edit.int(space,"mode",0)?;
                    edit.int(space,"flag",(flags & !PREVIOUS_SPACE) | FULL_WINDOW | if was_image { 0 } else { PREVIOUS_SPACE })
                })?;
                Ok(true)
            });
        }
        let area = preferred.and_then(|preferred| areas().find(|area| area.old() == preferred.old())
            .filter(|area| area.int("spacetype") != IMAGE_SPACE))
            .or_else(|| areas().filter(|area| area.int("spacetype") != IMAGE_SPACE)
                .max_by_key(|area| area.int("winx") * area.int("winy")));
        let Some(area) = area else {
            return Ok(false);
        };
        let key = Key::data(screen.old(), area.old());
        let active = Key::data(screen.old(), area.ptr("spacedata.first"));
        let region = [area.ptr("regionbase.first"), area.ptr("regionbase.last")];
        let saved = area.list("spacedata").find(|space| space.int("spacetype") == IMAGE_SPACE)
            .map(|space| Key::data(screen.old(), space.old()));
        let image = self.render_result_image()?;
        self.edit(|edit| {
            let next = match saved {
                Some(space) => {
                    edit.unlink(key, "spacedata", space)?;
                    space
                }
                None => {
                    let space = edit.add(screen.old(), "SpaceImage", 1)?;
                    edit.int(space, "spacetype", IMAGE_SPACE)?;
                    let region = edit.add(screen.old(), "ARegion", 1)?;
                    edit.push(space, "regionbase", region)?;
                    space
                }
            };
            let data = edit.value(next)?;
            let new_region = [data.ptr("regionbase.first"), data.ptr("regionbase.last")];
            let flags = data.int("flag");
            edit.prepend(key, "spacedata", next)?;
            edit.ptr(active, "regionbase.first", region[0])?;
            edit.ptr(active, "regionbase.last", region[1])?;
            edit.ptr(next, "regionbase.first", 0)?;
            edit.ptr(next, "regionbase.last", 0)?;
            edit.ptr(key, "regionbase.first", new_region[0])?;
            edit.ptr(key, "regionbase.last", new_region[1])?;
            edit.ptr(next, "image", image.old())?;
            edit.int(next, "mode", 0)?;
            edit.int(next, "flag", (flags | PREVIOUS_SPACE) & !FULL_WINDOW)?;
            edit.int(key, "spacetype", IMAGE_SPACE)
        })?;
        Ok(true)
    }

    pub fn render_view_cancel(&mut self, window: Option<Handle>, area: Handle) -> Result<bool> {
        let window = window.or_else(|| self.screen_window());
        let record = self.value(area)?;
        let Some(space) = record.follow("spacedata.first").filter(|space| space.int("spacetype") == IMAGE_SPACE) else {
            return Ok(false);
        };
        let flags = space.int("flag");
        let image = Key::data(area.owner(),space.old());
        if let Some(window) = window
            && self.screen_active(Some(window)).and_then(|screen| self.value(screen).ok())
                .is_some_and(|sc| sc.old() == area.owner() && sc.int("temp") != 0)
            && space.follow("image").is_some_and(|im| im.int("source") == 5 && im.int("type") == 4)
        { return self.screen_close_window(window); }
        let restore_full = flags & FULL_WINDOW != 0 && record.ptr("full") != 0;
        if flags & PREVIOUS_SPACE == 0 {
            if flags & FULL_WINDOW == 0 { return Ok(false); }
            self.edit_view_state(|edit| edit.int(image,"flag",flags & !FULL_WINDOW))?;
            if let Some(window) = window.filter(|_| restore_full) {
                return self.screen_full_area(window,Some(area),1,true);
            }
            return Ok(false);
        }
        let Some(previous) = space.follow("next") else {
            return Ok(false);
        };
        let old = Key::data(area.owner(), previous.old());
        let kind = previous.int("spacetype");
        let region = [record.ptr("regionbase.first"), record.ptr("regionbase.last")];
        let previous_region = [previous.ptr("regionbase.first"), previous.ptr("regionbase.last")];
        self.edit(|edit| {
            edit.unlink(area.key, "spacedata", old)?;
            edit.prepend(area.key, "spacedata", old)?;
            edit.ptr(old, "regionbase.first", 0)?;
            edit.ptr(old, "regionbase.last", 0)?;
            edit.ptr(image, "regionbase.first", region[0])?;
            edit.ptr(image, "regionbase.last", region[1])?;
            edit.ptr(area.key, "regionbase.first", previous_region[0])?;
            edit.ptr(area.key, "regionbase.last", previous_region[1])?;
            edit.int(image, "flag", flags & !(PREVIOUS_SPACE | FULL_WINDOW))?;
            edit.int(area.key,"spacetype",kind)
        })?;
        if let Some(window) = window.filter(|_| restore_full) {
            return self.screen_full_area(window,Some(area),1,true);
        }
        Ok(true)
    }
}
