//! Freestyle is generated at the pass boundary so both compositing and
//! multilayer EXR see the same scene-linear pixels the combined render gets.
use super::{
    NativeEngine, RenderOutput,
    passes::{ExportPass, Pass},
    render_err,
};
use ba_core::dom::render::freestyle::PASS_NAME;
use ba_protocol::CommandError;

#[cfg(test)]
#[path = "freestyle/tests.rs"]
mod tests;

pub(super) fn apply(
    engine: &NativeEngine,
    image: &mut RenderOutput,
    layer: &str,
    export: bool,
    requested: bool,
) -> Result<Option<ExportPass>, CommandError> {
    if image.engine == "wireframe" {
        return Ok(None);
    }
    let Some(lines) = engine
        .freestyle_layer_for_render(
            [image.width, image.height], Some(&image.engine), image.samples,
            &super::effective_cycles_backend(engine),
        )
        .map_err(render_err)?
    else {
        return Ok(None);
    };
    for warning in &lines.warnings {
        super::passes::warn(warning);
    }
    if lines.separate {
        if export || requested {
            return Ok(Some(ExportPass {
                layer: layer.into(),
                pass: Pass {
                    name: PASS_NAME.into(),
                    kind: "freestyle",
                    channels: "RGBA",
                    data: false,
                    configured: true,
                },
                pixel: lines.pixels,
                metadata: Vec::new(),
            }));
        }
    } else {
        lines.composite(image);
    }
    Ok(None)
}
