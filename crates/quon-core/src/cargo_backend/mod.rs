//! Cargo owns compatible package closures. Quon owns their published outputs.

mod analysis;
mod execute;
mod plan;

pub(crate) use analysis::{analysis_model, annotate_analysis};
pub(crate) use execute::{doctest_command, execute, key, output_build, test_env};
pub(crate) use plan::plan;
pub(crate) use plan::runner_tests;
