use super::{Handle, HostValue, Rna, Run, text};

pub(super) fn create(
    run: &mut Run<'_>,
    owner: Handle,
    collection: &str,
    args: &[HostValue],
) -> Rna<Option<Handle>> {
    Ok(Some(match collection {
        "freestyle_settings.linesets" => {
            run.engine.new_freestyle_lineset(owner, &text(args, 1)?)?
        }
        "freestyle_settings.modules" => run.engine.new_freestyle_module(owner)?,
        "geometry_modifiers" | "color_modifiers" | "alpha_modifiers" | "thickness_modifiers"
            if run.engine.value(owner)?.ty() == "FreestyleLineStyle" =>
        {
            run.engine.new_freestyle_modifier(
                owner,
                collection,
                &text(args, 1)?,
                &text(args, 2)?,
            )?
        }
        _ => return Ok(None),
    }))
}

pub(super) fn remove(
    run: &mut Run<'_>,
    owner: Handle,
    collection: &str,
    item: Handle,
) -> Rna<bool> {
    match collection {
        "freestyle_settings.linesets" | "freestyle_settings.modules" => {}
        "geometry_modifiers" | "color_modifiers" | "alpha_modifiers" | "thickness_modifiers"
            if run.engine.value(owner)?.ty() == "FreestyleLineStyle" => {}
        _ => return Ok(false),
    }
    run.engine.remove_freestyle_item(owner, collection, item)?;
    Ok(true)
}
