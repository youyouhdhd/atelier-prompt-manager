//! ATELIER's local service and domain boundaries.

pub mod api;
pub mod assets;
pub mod compiler;
pub mod conflict;
pub mod file_tx;
pub mod file_watch;
pub mod fs_guard;
pub mod git_exclude;
pub mod model;
pub mod patches;
mod piece_split;
pub mod presets;
pub mod project_probe;
mod rule_import;
pub mod security;
pub mod snapshot;
mod workbench;
