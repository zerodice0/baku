#include <algorithm>
#include "rb_bullet_api.cpp"

extern "C" {

struct BaBody {
  float mass, friction, restitution;
  float damping[2], thresholds[2];
  int kinematic, deactivation;
};

struct BaAxis {
  float lower, upper, stiffness, damping, velocity, force;
  int spring, motor;
};

struct BaJoint {
  BaAxis axes[6];
  float threshold;
  int iterations, enabled, suppress_contact;
};

rbCollisionShape *ba_bullet_shape(int kind, const float half[3], float margin,
                                  const float *vertices, int count, const unsigned (*triangles)[3],
                                  int triangle_count, bool active, bool custom)
{
  const float radius = std::max(half[0], half[1]);
  const float height = half[2];
  rbCollisionShape *shape = nullptr;
  switch (kind) {
    case 1: shape = RB_shape_new_sphere(std::max(radius, height)); break;
    case 2: shape = RB_shape_new_capsule(radius, std::max((height - radius) * 2.f, 0.f)); break;
    case 3: shape = RB_shape_new_cylinder(radius, height); break;
    case 4: shape = RB_shape_new_cone(radius, height * 2.f); break;
    case 5:
      if (count) {
        const bool volume = std::min(radius, height) > 0.f && half[0] > 0.f && half[1] > 0.f;
        bool embed = true;
        shape = RB_shape_new_convex_hull(vertices, 3 * sizeof(float), count,
                                         !custom && volume ? .04f : 0.f, &embed);
        if (!custom) {
          margin = embed && volume ? .04f : 0.f;
        }
      }
      break;
    case 6:
      if (count && triangle_count) {
        rbMeshData *mesh = RB_trimesh_data_new(triangle_count, count);
        RB_trimesh_add_vertices(mesh, const_cast<float *>(vertices), count, 3 * sizeof(float));
        for (int i = 0; i < triangle_count; i++) {
          RB_trimesh_add_triangle_indices(mesh, i, triangles[i][0], triangles[i][1], triangles[i][2]);
        }
        RB_trimesh_finish(mesh);
        shape = active ? RB_shape_new_gimpact_mesh(mesh) : RB_shape_new_trimesh(mesh);
      }
      break;
    case 7: shape = RB_shape_new_compound(); break;
  }
  if (!shape) {
    shape = RB_shape_new_box(half[0], half[1], half[2]);
  }
  RB_shape_set_margin(shape, margin);
  return shape;
}

static void ba_bullet_update_properties(rbRigidBody *body, const BaBody *props, bool mass, bool activation)
{
  RB_body_set_friction(body, props->friction);
  RB_body_set_restitution(body, props->restitution);
  RB_body_set_damping(body, props->damping[0], props->damping[1]);
  RB_body_set_sleep_thresh(body, props->thresholds[0], props->thresholds[1]);
  if (activation) {
    RB_body_set_activation_state(body, props->deactivation);
  }
  if (mass) {
    RB_body_set_mass(body, props->mass);
    RB_body_set_kinematic_state(body, props->kinematic);
  }
}

void ba_bullet_update_body(rbDynamicsWorld *world, rbRigidBody *body, const BaBody *props,
                           bool mass, bool activation, bool reregister)
{
  const int groups = body->col_groups;
  // Bullet tracks dynamic bodies separately and assigns broad-phase masks at
  // registration. Keep the computed kinematic velocity on the same body.
  if (reregister) {
    RB_dworld_remove_body(world, body);
  }
  ba_bullet_update_properties(body, props, mass, activation);
  if (reregister) {
    RB_dworld_add_body(world, body, groups);
    if (props->mass > 0.f) {
      RB_body_activate(body);
    }
  }
}

rbRigidBody *ba_bullet_add_body(rbDynamicsWorld *world, rbCollisionShape *shape, const float *p,
                               const float *q, const BaBody *props, int locks, int groups,
                               bool start_asleep)
{
  auto *body = RB_body_new(shape, p, q);
  ba_bullet_update_properties(body, props, false, true);
  if (start_asleep) {
    RB_body_deactivate(body);
  }
  RB_body_set_linear_factor(body, !(locks & 1), !(locks & 2), !(locks & 4));
  RB_body_set_angular_factor(body, !(locks & 8), !(locks & 16), !(locks & 32));
  RB_body_set_mass(body, props->mass);
  RB_body_set_kinematic_state(body, props->kinematic);
  RB_dworld_add_body(world, body, groups);
  return body;
}

void ba_bullet_scale(rbRigidBody *body, rbCollisionShape *shape, const float *scale,
                     float embedded_margin)
{
  RB_body_set_scale(body, scale);
  if (embedded_margin >= 0.f) {
    RB_shape_set_margin(shape, embedded_margin * std::min({scale[0], scale[1], scale[2]}));
  }
}

void ba_bullet_drive(rbRigidBody *body, const float *p, const float *q)
{
  RB_body_activate(body);
  RB_body_set_loc_rot(body, p, q);
}

void ba_bullet_body_state(rbRigidBody *body, float *p, float *q, float *v)
{
  RB_body_get_position(body, p);
  RB_body_get_orientation(body, q);
  if (v) {
    RB_body_get_linear_velocity(body, v);
  }
}

void ba_bullet_update_joint(rbConstraint *joint, int kind, bool legacy, const BaJoint *params,
                            bool init, bool enabled_changed)
{
  const auto *axes = params->axes;
  switch (kind) {
    case 1: RB_constraint_set_limits_hinge(joint, axes[5].lower, axes[5].upper); break;
    case 3: RB_constraint_set_limits_slider(joint, axes[0].lower, axes[0].upper); break;
    case 9: RB_constraint_set_limits_piston(joint, axes[0].lower, axes[0].upper,
                                          axes[3].lower, axes[3].upper); break;
    case 6:
      for (int i = 0; i < 6; i++) {
        const auto &axis = axes[i];
        if (legacy) {
          RB_constraint_set_spring_6dof_spring(joint, i, axis.spring);
          if (axis.spring) {
            RB_constraint_set_stiffness_6dof_spring(joint, i, axis.stiffness);
            RB_constraint_set_damping_6dof_spring(joint, i, axis.damping);
          }
        }
        else {
          RB_constraint_set_spring_6dof_spring2(joint, i, axis.spring);
          if (axis.spring) {
            RB_constraint_set_stiffness_6dof_spring2(joint, i, axis.stiffness);
            RB_constraint_set_damping_6dof_spring2(joint, i, axis.damping);
          }
        }
      }
      if (init) {
        if (legacy) {
          RB_constraint_set_equilibrium_6dof_spring(joint);
        }
        else {
          RB_constraint_set_equilibrium_6dof_spring2(joint);
        }
      }
      if (!legacy) {
        for (int i = 0; i < 6; i++) {
          RB_constraint_set_limits_6dof_spring2(joint, i, axes[i].lower, axes[i].upper);
        }
        break;
      }
      [[fallthrough]];
    case 5:
      for (int i = 0; i < 6; i++) {
        RB_constraint_set_limits_6dof(joint, i, axes[i].lower, axes[i].upper);
      }
      break;
    case 11:
      RB_constraint_set_enable_motor(joint, axes[0].motor, axes[3].motor);
      RB_constraint_set_max_impulse_motor(joint, axes[0].force, axes[3].force);
      RB_constraint_set_target_velocity_motor(joint, axes[0].velocity, axes[3].velocity);
      break;
  }
  if (enabled_changed) {
    RB_constraint_set_enabled(joint, params->enabled);
  }
  RB_constraint_set_breaking_threshold(joint, params->threshold);
  RB_constraint_set_solver_iterations(joint, params->iterations);
}

rbConstraint *ba_bullet_add_joint(rbDynamicsWorld *world, rbRigidBody *a, rbRigidBody *b,
                                 const float *position, const float *quaternion, int kind,
                                 bool legacy, const BaJoint *params)
{
  float p[3] = {position[0], position[1], position[2]};
  float q[4] = {quaternion[0], quaternion[1], quaternion[2], quaternion[3]};
  rbConstraint *joint = nullptr;
  switch (kind) {
    case 0: joint = RB_constraint_new_point(p, a, b); break;
    case 1: joint = RB_constraint_new_hinge(p, q, a, b); break;
    case 3: joint = RB_constraint_new_slider(p, q, a, b); break;
    case 5: joint = RB_constraint_new_6dof(p, q, a, b); break;
    case 6: joint = legacy ? RB_constraint_new_6dof_spring(p, q, a, b)
                           : RB_constraint_new_6dof_spring2(p, q, a, b); break;
    case 8: joint = RB_constraint_new_fixed(p, q, a, b); break;
    case 9: joint = RB_constraint_new_piston(p, q, a, b); break;
    case 11: joint = RB_constraint_new_motor(p, q, a, b); break;
  }
  if (joint) {
    ba_bullet_update_joint(joint, kind, legacy, params, true, true);
    RB_dworld_add_constraint(world, joint, params->suppress_contact);
  }
  return joint;
}

void ba_bullet_sync_joint(rbDynamicsWorld *world, rbConstraint *joint, int kind, bool legacy,
                          const BaJoint *params, bool filter_changed, bool enabled_changed)
{
  if (filter_changed) {
    RB_dworld_remove_constraint(world, joint);
    RB_dworld_add_constraint(world, joint, params->suppress_contact);
  }
  ba_bullet_update_joint(joint, kind, legacy, params, false, enabled_changed);
}

} // extern "C"
