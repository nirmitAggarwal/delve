//! Command library and workflow automation.
//!
//! The subsystems are deliberately separate:
//!
//! * `model`  — serialisable commands, workflow graphs and nodes.
//! * `store`  — XDG persistence, built-ins and legacy migration.
//! * `graph`  — validation, dependency order and layout maths.
//! * `engine` — GTK-free dependency-driven process execution.
//! * `ui`     — the Workflow Studio front end.

pub mod engine;
pub mod graph;
pub mod model;
pub mod store;
pub mod ui;
