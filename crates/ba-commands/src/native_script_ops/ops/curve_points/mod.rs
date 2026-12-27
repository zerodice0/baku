use super::*;
use super::armature_edit::{CANCELLED, FINISHED, boolean};

mod cloud;
pub(super) mod curve;
mod particle;

pub(super) const RUN_OPS: &[RunOp] = &[];

macro_rules! ops {
    ($($id:literal => [$($key:literal),*] $poll:path, $run:expr;)*) => {
        &[$(Op { id: $id, keys: &[$($key),*], poll: $poll, run: $run }),*]
    };
}

pub(super) const OPS: &[Op] = ops! {
    "boid.rule_del" => [] always, |e,_,t,_| particle::boid(e,t,false,"REMOVE");
    "boid.rule_move_down" => [] always, |e,_,t,_| particle::boid(e,t,false,"DOWN");
    "boid.rule_move_up" => [] always, |e,_,t,_| particle::boid(e,t,false,"UP");
    "boid.state_add" => [] always, |e,_,t,_| particle::boid(e,t,true,"ADD");
    "boid.state_del" => [] always, |e,_,t,_| particle::boid(e,t,true,"REMOVE");
    "boid.state_move_down" => [] always, |e,_,t,_| particle::boid(e,t,true,"DOWN");
    "boid.state_move_up" => [] always, |e,_,t,_| particle::boid(e,t,true,"UP");
    "curve.pen" => ["extend", "deselect", "toggle", "deselect_all", "select_passthrough", "extrude_point", "extrude_handle", "delete_point", "insert_point", "move_segment", "select_point", "move_point", "close_spline", "close_spline_method", "toggle_vector", "cycle_handle_type"] curve::legacy_pen_poll, |e,a,t,_| curve::pen(e,a,t,false);
    "curve.select_linked_pick" => ["deselect"] curve::legacy_pick_poll, |e,a,t,_| curve::legacy_selection(e,a,t,false);
    "curve.shortest_path_pick" => [] curve::legacy_pick_poll, |e,a,t,_| curve::legacy_selection(e,a,t,true);
    "curves.pen" => ["extend", "deselect", "toggle", "deselect_all", "select_passthrough", "extrude_point", "extrude_handle", "delete_point", "insert_point", "move_segment", "select_point", "move_point", "cycle_handle_type", "size"] always, |e,a,t,_| curve::pen(e,a,t,true);
    "curves.select_linked_pick" => ["deselect"] curve::modern_pick_poll, |e,a,t,_| curve::modern_selection(e,a,t);
    "font.selection_set" => [] curve::font_poll, |e,_,t,_| curve::font_selection(e,t);
    "font.unlink" => [] always, |e,_,t,_| curve::font_unlink(e,t);
    "particle.brush_edit" => ["stroke", "pen_flip"] particle::brush_poll, |e,a,t,_| particle::brush(e,a,t);
    "particle.connect_hair" => ["all"] always, |e,a,t,_| particle::attachment(e,a,t,true);
    "particle.copy_particle_systems" => ["space", "remove_target_particles", "use_active"] particle::copy_poll, |e,a,t,w| particle::copy(e,a,t,w,false);
    "particle.delete" => ["type"] particle::edit_poll, |e,a,t,_| particle::geometry(e,a,t,"DELETE");
    "particle.disconnect_hair" => ["all"] always, |e,a,t,_| particle::attachment(e,a,t,false);
    "particle.duplicate_particle_system" => ["use_duplicate_settings"] particle::object_poll, |e,a,t,w| particle::copy(e,a,t,w,true);
    "particle.mirror" => [] particle::mirror_poll, |e,_,t,_| particle::mirror(e,t);
    "particle.shape_cut" => [] particle::shape_poll, |e,_,t,w| particle::shape(e,t,w);
    "particle.dupliob_copy" => [] always, |e,_,t,_| particle::list(e,t,false,"COPY");
    "particle.dupliob_move_down" => [] always, |e,_,t,_| particle::list(e,t,false,"DOWN");
    "particle.dupliob_move_up" => [] always, |e,_,t,_| particle::list(e,t,false,"UP");
    "particle.dupliob_refresh" => [] always, |e,_,t,_| particle::list(e,t,false,"REFRESH");
    "particle.dupliob_remove" => [] always, |e,_,t,_| particle::list(e,t,false,"REMOVE");
    "particle.edited_clear" => [] particle::toggle_poll, |e,_,t,_| particle::clear(e,t);
    "particle.hide" => ["unselected"] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"HIDE");
    "particle.new" => [] particle::has_system, |e,_,t,_| particle::new_settings(e,t);
    "particle.particle_edit_toggle" => [] particle::toggle_poll, |e,_,t,_| particle::toggle(e,t);
    "particle.particle_system_remove_all" => [] particle::object_poll, |e,_,t,_| particle::remove_all(e,t);
    "particle.rekey" => ["keys_number"] particle::edit_poll, |e,a,t,_| particle::geometry(e,a,t,"REKEY");
    "particle.remove_doubles" => ["threshold"] particle::edit_poll, |e,a,t,_| particle::geometry(e,a,t,"REMOVE_DOUBLES");
    "particle.reveal" => ["select"] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"REVEAL");
    "particle.select_all" => ["action"] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"ALL");
    "particle.select_less" => [] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"LESS");
    "particle.select_linked" => [] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"LINKED");
    "particle.select_linked_pick" => ["deselect", "location"] particle::view_poll, |e,a,t,_| particle::pick(e,a,t);
    "particle.select_more" => [] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"MORE");
    "particle.select_random" => ["ratio", "seed", "action", "type"] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"RANDOM");
    "particle.select_roots" => ["action"] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"ROOTS");
    "particle.select_tips" => ["action"] particle::edit_poll, |e,a,t,_| particle::selection(e,a,t,"TIPS");
    "particle.subdivide" => [] particle::edit_poll, |e,a,t,_| particle::geometry(e,a,t,"SUBDIVIDE");
    "particle.target_move_down" => [] always, |e,_,t,_| particle::list(e,t,true,"DOWN");
    "particle.target_move_up" => [] always, |e,_,t,_| particle::list(e,t,true,"UP");
    "particle.target_remove" => [] always, |e,_,t,_| particle::list(e,t,true,"REMOVE");
    "particle.unify_length" => [] particle::view_poll, |e,a,t,_| particle::geometry(e,a,t,"UNIFY");
    "particle.weight_set" => ["factor"] particle::edit_poll, |e,a,t,_| particle::geometry(e,a,t,"WEIGHT");
    "pointcloud.attribute_set" => ["value_float", "value_float_vector_2d", "value_float_vector_3d", "value_float_vector_4d", "value_int", "value_int_vector_2d", "value_color", "value_bool"] cloud::attribute_poll, |e,a,t,_| cloud::attribute(e,a,t);
    "pointcloud.delete" => [] cloud::edit_poll, |e,a,t,w| cloud::topology(e,a,t,"DELETE",w);
    "pointcloud.duplicate" => [] cloud::edit_poll, |e,a,t,w| cloud::topology(e,a,t,"DUPLICATE",w);
    "pointcloud.duplicate_move" => ["POINTCLOUD_OT_duplicate", "TRANSFORM_OT_translate"] cloud::edit_poll, |e,a,t,w| cloud::topology(e,a,t,"MOVE",w);
    "pointcloud.select_all" => ["action"] cloud::poll, |e,a,t,_| cloud::selection(e,a,t,false);
    "pointcloud.select_random" => ["seed", "probability"] cloud::poll, |e,a,t,_| cloud::selection(e,a,t,true);
    "pointcloud.separate" => [] cloud::edit_poll, |e,a,t,w| cloud::topology(e,a,t,"SEPARATE",w);
};

fn always(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn done(changed: bool) -> &'static str { if changed { FINISHED } else { CANCELLED } }

fn numbers<const N: usize>(v: &Value, label: &str) -> Rna<[f32;N]> {
    let values = v.as_array().filter(|a| a.len() == N).ok_or_else(|| ShimError::value(format!("{label} must have {N} components")))?;
    let mut out = [0.;N];
    for (out, value) in out.iter_mut().zip(values) {
        *out = value.as_f64().map(|v| v as f32).filter(|v| v.is_finite()).ok_or_else(|| ShimError::value(format!("invalid {label} component")))?;
    }
    Ok(out)
}

use super::viewport::region as viewport_region;
