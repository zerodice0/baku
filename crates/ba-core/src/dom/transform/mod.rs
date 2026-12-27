//! Transform math shared by editor conversions and compound operators.

use glam::{DMat3, DVec3};
use rayon::prelude::*;

mod animation;
mod auto_merge;
mod geometry;
mod mesh_keys;
mod mesh_uv;
mod nla;
mod pose;
mod sculpt;
mod texture_space;
mod view_pan;

pub use animation::KeyTransform;
pub use geometry::{Geometry, GeometryPoint, ValueTarget};
pub use nla::NlaTransform;
pub use pose::PoseTransform;

/// The value expressed in the chosen transform orientation.
#[derive(Clone, Copy, Debug)]
pub enum Affine {
    Move(DVec3),
    Rotate(DVec3, f64),
    /// Scale factors and whether Blender's mirror tool supplied them.
    Scale(DVec3, bool),
}

impl Affine {
    pub fn linear(self, basis: DMat3, weight: f64) -> DMat3 {
        match self {
            Self::Move(_) => DMat3::IDENTITY,
            Self::Rotate(axis, angle) if axis == DVec3::ZERO => DMat3::from_diagonal(DVec3::splat((angle * weight).cos())),
            Self::Rotate(axis, angle) => DMat3::from_axis_angle((basis * axis).normalize(), angle * weight),
            Self::Scale(scale, _) => basis * DMat3::from_diagonal(DVec3::ONE.lerp(scale, weight)) * basis.inverse(),
        }
    }

    pub fn offset(self, basis: DMat3, weight: f64) -> DVec3 {
        match self {
            Self::Move(delta) => basis * delta * weight,
            _ => DVec3::ZERO,
        }
    }
}

/// A resolved transform. The pivot and positions are in the same space; the
/// basis columns map orientation-local components into that space.
#[derive(Clone, Copy, Debug)]
pub struct Transform {
    pub mode: Mode,
    pub pivot: DVec3,
    pub basis: DMat3,
}

#[derive(Clone, Copy, Debug)]
pub enum Mode {
    Affine(Affine),
    /// Shift along `direction` in proportion to distance along `across`.
    Shear { direction: DVec3, across: DVec3, factor: f64 },
    /// Positive distances pull toward the pivot. `axes` masks orientation-local components.
    PushPull { distance: f64, axes: [bool; 3] },
    ToSphere { radius: f64, factor: f64 },
    Align,
    /// Move to the pivot without turning or scaling anything.
    Collapse,
}

impl Transform {
    /// Apply to one point. An adapter passes its own pivot for individual origins.
    pub fn map_point(self, position: DVec3, weight: f64) -> DVec3 {
        if weight == 0. { return position; }
        match self.mode {
            Mode::Affine(Affine::Move(delta)) => position + self.basis * delta * weight,
            Mode::Affine(change) => self.pivot + change.linear(self.basis, weight) * (position - self.pivot),
            Mode::Shear { direction, across, factor } => {
                let relative = self.basis.inverse() * (position - self.pivot);
                position + self.basis * direction * (relative.dot(across) * factor * weight)
            }
            Mode::PushPull { distance, axes } => {
                let mut direction = self.pivot - position;
                if axes.iter().any(|&on| on) {
                    let mask = DVec3::from_array(axes.map(|on| if on { 1. } else { 0. }));
                    direction = self.basis * (self.basis.inverse() * direction * mask);
                }
                position + direction.normalize_or_zero() * (distance * weight)
            }
            Mode::Align | Mode::Collapse => position.lerp(self.pivot, weight),
            Mode::ToSphere { radius, factor } => {
                let offset = position - self.pivot;
                let length = offset.length();
                if length == 0. { position } else {
                    let blend = factor.clamp(0., 1.) * weight;
                    self.pivot + offset * ((1. - blend) + radius / length * blend)
                }
            }
        }
    }

    /// Transform a contiguous position column in place. Missing weights mean full influence.
    /// With weights, the slice must have the same length as the positions.
    pub fn apply(self, positions: &mut [DVec3], weights: Option<&[f64]>) {
        let apply = |i: usize, position: &mut DVec3| {
            *position = self.map_point(*position, weights.map_or(1., |weights| weights[i]));
        };
        if let Some(weights) = weights { assert_eq!(positions.len(), weights.len()); }
        if weights.is_none() && let Mode::Affine(change) = self.mode {
            let linear = change.linear(self.basis, 1.);
            let offset = match change {
                Affine::Move(_) => change.offset(self.basis, 1.),
                _ => self.pivot - linear * self.pivot,
            };
            let apply = |position: &mut DVec3| *position = linear * *position + offset;
            if positions.len() >= 4096 { positions.par_iter_mut().for_each(apply); }
            else { positions.iter_mut().for_each(apply); }
        } else if positions.len() >= 4096 {
            positions.par_iter_mut().enumerate().for_each(|(i, position)| apply(i, position));
        } else {
            positions.iter_mut().enumerate().for_each(|(i, position)| apply(i, position));
        }
    }
}
