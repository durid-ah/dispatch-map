//! radio-transcriber library: shared contracts and pipeline components.
//!
//! The binary (`src/main.rs`) wires these modules together. Exposing them as a
//! library lets public APIs be developed and tested independently before they
//! are wired into the service entry point.

pub mod config;
pub mod file_ingest;
pub mod models;
pub mod transcriber;
pub mod types;
pub mod vad;
