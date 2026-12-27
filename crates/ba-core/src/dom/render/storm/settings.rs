use crate::dom::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value;

pub const ENGINE: &str = "HYDRA_STORM";
pub const ADDON: &str = "hydra_storm";
const STATIC: i64 = 16;
const INT: i64 = 1;
const FLOAT: i64 = 2;
const GROUP: i64 = 6;
const BOOLEAN: i64 = 10;

#[derive(Clone, Copy)]
pub enum Setting {
    MaxLights,
    TinyPrimCulling,
    VolumeStep,
    VolumeLightingStep,
    VolumeFieldMemory,
}

#[derive(Clone, Copy)]
pub enum Scalar {
    Int(i32),
    Bool(bool),
    Float(f32),
}

impl Setting {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "max_lights" => Self::MaxLights,
            "use_tiny_prim_culling" => Self::TinyPrimCulling,
            "volume_raymarching_step_size" => Self::VolumeStep,
            "volume_raymarching_step_size_lighting" => Self::VolumeLightingStep,
            "volume_max_texture_memory_per_field" => Self::VolumeFieldMemory,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::MaxLights => "max_lights",
            Self::TinyPrimCulling => "use_tiny_prim_culling",
            Self::VolumeStep => "volume_raymarching_step_size",
            Self::VolumeLightingStep => "volume_raymarching_step_size_lighting",
            Self::VolumeFieldMemory => "volume_max_texture_memory_per_field",
        }
    }

    pub fn default(self) -> Scalar {
        match self {
            Self::MaxLights => Scalar::Int(16),
            Self::TinyPrimCulling => Scalar::Bool(false),
            Self::VolumeStep => Scalar::Float(1.),
            Self::VolumeLightingStep => Scalar::Float(10.),
            Self::VolumeFieldMemory => Scalar::Float(128.),
        }
    }

    pub fn read(self, scene: Value<'_>, viewport: bool) -> Scalar {
        let item = scene.follow("id.system_properties")
            .and_then(|root| member(root, ADDON))
            .and_then(|group| member(group, context(viewport)))
            .and_then(|group| member(group, self.name()));
        match (self.default(), item) {
            (Scalar::Int(_), Some(v)) if v.int("type") == INT => Scalar::Int((v.int("data.val") as i32).clamp(0, 16)),
            (Scalar::Bool(_), Some(v)) if v.int("type") == BOOLEAN => Scalar::Bool(v.int("data.val") != 0),
            (Scalar::Float(_), Some(v)) if v.int("type") == FLOAT => Scalar::Float(v.float("data.val")),
            (default, _) => default,
        }
    }
}

pub(super) struct Options {
    pub lights: usize,
    pub tiny: bool,
    pub step: f32,
    pub light_step: f32,
    pub field_bytes: usize,
}

impl Options {
    pub fn read(scene: Value<'_>, viewport: bool) -> Self {
        let Scalar::Int(lights) = Setting::MaxLights.read(scene, viewport) else { unreachable!() };
        let Scalar::Bool(tiny) = Setting::TinyPrimCulling.read(scene, viewport) else { unreachable!() };
        let float = |field: Setting| match field.read(scene, viewport) {
            Scalar::Float(x) => x,
            _ => unreachable!(),
        };
        Self {
            lights: lights as usize, tiny,
            step: float(Setting::VolumeStep),
            light_step: float(Setting::VolumeLightingStep),
            field_bytes: (float(Setting::VolumeFieldMemory) * (1024. * 1024.)) as usize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn storm_settings_roundtrip_final_and_viewport_without_custom_properties() -> Result<()> {
        with_storm_registered(|| {
            let mut engine = NativeEngine::new()?;
            let scene = engine.active_scene()?;
            engine.set_json(scene, "render.engine", json!(ENGINE))?;
            engine.set_json(scene, "hydra_storm.final.max_lights", json!(300))?;
            engine.set_json(scene, "hydra_storm.viewport.max_lights", json!(-2))?;
            engine.set_json(scene, "hydra_storm.final.use_tiny_prim_culling", json!(true))?;
            engine.set_json(scene, "hydra_storm.final.volume_raymarching_step_size", json!(0.375))?;
            engine.set_json(scene, "hydra_storm.viewport.volume_raymarching_step_size_lighting", json!(-2.5))?;
            let copy = NativeEngine::from_bytes(&engine.exact_save())?;
            let scene = copy.active_scene()?;
            let v = copy.value(scene)?;
            let root = v.follow("id.system_properties").expect("Storm settings root");
            let groups = member(root, ADDON).expect("Storm settings group");
            let viewport = member(groups, "viewport").expect("Storm settings viewport");
            let max = member(viewport, "max_lights").expect("Storm max lights");
            assert_eq!(max.int("flag") & STATIC, STATIC);
            assert_eq!(max.int("data.val"), 0);
            assert_eq!(copy.get_json(scene, "render.engine")?, json!(ENGINE));
            assert_eq!(copy.get_json(scene, "hydra_storm.final.max_lights")?, json!(16));
            assert_eq!(copy.get_json(scene, "hydra_storm.viewport.use_tiny_prim_culling")?, json!(false));
            assert_eq!(copy.get_json(scene, "hydra_storm.final.use_tiny_prim_culling")?, json!(true));
            assert_eq!(copy.get_json(scene, "hydra_storm.final.volume_raymarching_step_size")?, json!(0.375));
            assert_eq!(copy.get_json(scene, "hydra_storm.viewport.volume_raymarching_step_size_lighting")?, json!(-2.5));
            assert_eq!(copy.get_json(scene, "hydra_storm.final.volume_max_texture_memory_per_field")?, json!(128.));
            assert!(v.follow("id.properties").and_then(|root| member(root, ADDON)).is_none());
            Ok(())
        })
    }
}

fn context(viewport: bool) -> &'static str { if viewport { "viewport" } else { "final" } }
fn member<'a>(parent: Value<'a>, name: &str) -> Option<Value<'a>> {
    (parent.ty() == "IDProperty" && parent.int("type") == GROUP).then_some(parent)?
        .list("data.group").find(|p| p.string("name") == name)
}

thread_local! { static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

/// Temporary render-engine registration for a synchronous Python add-on call.
pub fn with_storm_registered<T>(call: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) { REGISTERED.set(self.0); }
    }
    let _restore = Restore(REGISTERED.replace(true));
    call()
}

impl NativeEngine {
    pub fn storm_enabled(&self) -> Result<bool> {
        if REGISTERED.get() { return Ok(true); }
        self.with_user_preferences(|user| {
            Ok(user.list(user.root(), "addons").any(|addon| user.text(addon, "module") == Some(ADDON)))
        })
    }

    pub fn set_storm_enabled(&mut self, enabled: bool) -> Result<()> {
        self.edit_user_preferences(|user| {
            let root = user.root();
            let addon = user.list(root, "addons").find(|&addon| user.text(addon, "module") == Some(ADDON));
            match (enabled, addon) {
                (true, None) => {
                    let addon = user.add("bAddon")?;
                    user.set_text(addon, "module", ADDON)?;
                    user.push(root, "addons", addon)?;
                }
                (false, Some(addon)) => user.unlink(root, "addons", addon)?,
                _ => {}
            }
            Ok(())
        })
    }

    pub(crate) fn set_storm_setting(&mut self, scene: Handle, viewport: bool, setting: Setting, scalar: Scalar) -> Result<()> {
        self.writable(scene)?;
        self.edit(|edit| {
            let owner = scene.owner();
            let newer = |edit: &mut crate::dom::Edit<'_>, name: &str, kind| -> Result<Key> {
                let key = edit.add(owner, "IDProperty", 1)?;
                edit.string(key, "name", name)?;
                edit.int(key, "type", kind)?;
                edit.int(key, "flag", STATIC)?;
                Ok(key)
            };
            fn child<'a>(edit: &mut crate::dom::Edit<'a>, (parent,old):(Key,Option<Value<'a>>),
                name:&str,kind:i64, newer:impl FnOnce(&mut crate::dom::Edit<'a>,&str,i64)->Result<Key>,
            ) -> Result<(Key,Option<Value<'a>>)> {
                if old.is_some_and(|group| group.int("type") != GROUP) {
                    return Err(ShimError::value("expected an IDProperty group"));
                }
                if let Some(value) = old.and_then(|group| member(group,name)) {
                    let key = Key::data(parent.owner,value.old());
                    if value.int("type") == kind { return Ok((key,Some(value))); }
                    edit.unlink(parent,"data.group",key)?;
                    super::super::super::custom::delete_property_tree(edit,key)?;
                } else {
                    edit.int(parent,"len",old.map_or(0,|group| group.int("len"))+1)?;
                }
                let key = newer(edit,name,kind)?;
                edit.push(parent,"data.group",key)?;
                Ok((key,None))
            }
            let root = match edit.value(scene.key)?.follow("id.system_properties") {
                Some(old) => (Key::data(owner, old.old()),Some(old)),
                None => {
                    let group = newer(edit, "system_properties", GROUP)?;
                    edit.ptr(scene.key, "id.system_properties", group.old())?;
                    (group,None)
                }
            };
            let storm = child(edit,root,ADDON,GROUP,newer)?;
            let group = child(edit,storm,context(viewport),GROUP,newer)?;
            match (setting.default(), scalar) {
                (Scalar::Int(_), Scalar::Int(value)) => {
                    let (key,_) = child(edit,group,setting.name(),INT,newer)?;
                    edit.int(key, "data.val", i64::from(value.clamp(0, 16)))
                }
                (Scalar::Bool(_), Scalar::Bool(value)) => {
                    let (key,_) = child(edit,group,setting.name(),BOOLEAN,newer)?;
                    edit.int(key, "data.val", i64::from(value))
                }
                (Scalar::Float(_), Scalar::Float(value)) if value.is_finite() => {
                    let (key,_) = child(edit,group,setting.name(),FLOAT,newer)?;
                    edit.floats(key, "data.val", &[value])
                }
                _ => Err(ShimError::value(setting.name())),
            }
        })
    }
}
