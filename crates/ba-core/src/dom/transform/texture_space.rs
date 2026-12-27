use crate::dom::{Handle, NativeEngine, Result, ShimError};
use super::Affine;
use glam::{DMat3, DVec3};

impl NativeEngine {
    pub fn transform_texture_space(&mut self, object: Handle, change: Affine, world: DMat3, basis: DMat3) -> Result<()> {
        let data = self.ptr(object, "data")?.ok_or_else(|| ShimError::unsupported("object has no texture space"))?;
        let raw = self.value(data)?;
        let flags = raw.int("texflag");
        let display = self.value(object)?.int("dtx");
        let (loc, size) = match raw.ty() {
            "Mesh" => { let (_, loc, size) = self.api_mesh_texspace(data)?; (loc, size) }
            "Curve" | "MetaBall" => {
                let get = |path| {
                    let v = self.get_json(data, path)?;
                    let arr = v.as_array().filter(|a| a.len() == 3).ok_or_else(|| ShimError::invalid("texture space vector"))?;
                    Ok::<_, ShimError>(std::array::from_fn(|i| arr[i].as_f64().unwrap_or(f64::NAN) as f32))
                };
                (get("texspace_location")?, get("texspace_size")?)
            }
            _ => return Err(ShimError::unsupported("object has no texture space")),
        };
        let inverse = world.inverse();
        let (loc, size) = match change {
            Affine::Move(_) => ((DVec3::from_array(loc.map(f64::from)) + inverse * change.offset(basis, 1.)).as_vec3().to_array(), size),
            Affine::Scale(..) => {
                let m = inverse * change.linear(basis, 1.) * world;
                (loc, std::array::from_fn(|i| size[i] * m.col(i).length().copysign(m.col(i)[i]) as f32))
            }
            Affine::Rotate(..) => (loc, size),
        };
        if !loc.into_iter().chain(size).all(f32::is_finite) { return Err(ShimError::value("nonfinite texture space")); }
        self.writable(data)?;
        self.writable(object)?;
        self.edit(|edit| {
            edit.int(object.key, "dtx", display | 4)?;
            edit.int(data.key, "texflag", flags & !1)?;
            edit.floats(data.key, "loc", &loc)?;
            edit.floats(data.key, "size", &size)
        })
    }
}
