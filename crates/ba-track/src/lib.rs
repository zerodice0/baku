//! Feature detection, marker tracking and camera solving.

mod camera;
mod detect;
mod numeric;
mod region;
mod solve;

pub use camera::{Distortion, Intrinsics};
pub use detect::{DetectOptions, Detector, Feature, detect};
pub use region::{GrayImage, MotionModel, Region, TrackPyramid, TrackerOptions, track_prepared, track_region};
pub use solve::{Observation, Pose, Reconstruction, Refine, SolveOptions, homography, plane_homography, project_homography, solve, solve_with_progress};
