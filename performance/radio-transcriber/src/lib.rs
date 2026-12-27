//! radio-transcriber library: shared contracts, pipeline orchestration, and components.
//!
//! The binary (`src/main.rs`) is a thin entry point that runs pre-flight checks,
//! wires signal handling, and invokes [`pipeline::run_pipeline`].

pub mod config;
pub mod file_ingest;
pub mod models;
pub mod pipeline;
pub mod speaker;
#[cfg(test)]
pub(crate) mod test_support;
pub mod transcriber;
pub mod types;
pub mod vad;
