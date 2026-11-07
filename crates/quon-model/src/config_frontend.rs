//! Versioned JSON protocol for file-based configuration frontends.
//!
//! A plugin reads one request from stdin and writes one response to stdout.
//! Diagnostics about source files are returned in the response; stderr is
//! reserved for failures to read or write the protocol itself.

use crate::diagnostic::Diagnostic;
use crate::{ConfigOptionDef, PresetDef};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Protocol version understood by this Quon release.
pub const VERSION: u32 = 1;

/// Load one root configuration file and its transitive includes.
#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub version: u32,
    /// Absolute path; nested includes resolve relative to their containing file.
    pub path: PathBuf,
}

/// Declarations before option resolution or configuration code generation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Declarations {
    pub options: BTreeMap<String, ConfigOptionDef>,
    pub presets: BTreeMap<String, PresetDef>,
    /// Canonical paths of all files read, sorted and deduplicated.
    pub inputs: Vec<PathBuf>,
}

/// A successful load or source diagnostics, with the responder's version.
#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub result: Result<Declarations, Vec<Diagnostic>>,
}
