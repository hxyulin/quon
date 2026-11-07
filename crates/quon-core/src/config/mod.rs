//! Config resolution: turns a validated [`quon_model::BuildModel`] into a
//! flattened [`quon_model::ResolvedConfig`] for a chosen profile.
//!
//! Resolution is the last "parse + validate + resolve" step before the
//! scheduler/compile path takes over. It walks the profile inheritance
//! chain, layers preset and external overrides on top of option defaults,
//! validates ranges/choices, iterates a selects/depends fixed point, and
//! interpolates `${OPTION}` references in string-typed values.

mod interpolate;
pub mod overrides;
pub(crate) mod profile;
mod resolve;
mod select;

pub use overrides::{
    DEFAULT_ENV_PREFIX, DEFAULT_OVERRIDE_FILENAME, load_env_overrides, load_override_file,
    merge_overrides,
};
pub use resolve::resolve;
pub use select::{RunSelection, run_entry_names, select_run};
