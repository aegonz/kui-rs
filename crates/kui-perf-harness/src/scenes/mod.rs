//! Scene fixtures registered with the harness.
//!
//! Each module here implements [`crate::scene::Scene`]. Register new
//! scenes by adding them to [`crate::scene::all_scenes`].

pub mod animated_boundary;
pub mod animated_boundary_heavy;
pub mod chart_grid_stress;
pub mod helpers;
pub mod realistic_dashboard;
pub mod single_chart_crosshair;
pub mod synthetic_input_demo;
pub mod text_lock_churn;
pub mod workspace_multipanel;
