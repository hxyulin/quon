//! Cargo-owned builds and their outputs in Quon's artifact graph.

use serde::{Deserialize, Serialize};

/// One Cargo feature and target domain. Cargo owns its dependency closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CargoBuild {
    pub name: String,
    pub workspace: String,
    /// Quon target name, or `host`.
    pub target: String,
    pub roots: Vec<CargoBuildRoot>,
    pub outputs: Vec<CargoBuildOutput>,
    pub host_tests: bool,
    /// Compile the source-pinned host Dependency set in a generated workspace.
    #[serde(default)]
    pub external: bool,
}

/// A package selected on Cargo's command line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CargoBuildRoot {
    pub package: String,
    /// Includes `default` when requested and declared by the package.
    pub features: Vec<String>,
}

/// A declared output. Cargo's intermediate dependencies stay out of the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CargoBuildOutput {
    /// Name in Quon's artifact namespace.
    pub name: String,
    /// Cargo's opaque package identity from metadata.
    pub package_id: String,
    /// Absolute source path identifies the target in Cargo's messages.
    pub source: String,
    pub selector: CargoTarget,
    /// Flags for this final target only.
    pub rustc_flags: Vec<String>,
}

/// Cargo target selection, independent of Quon's artifact names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CargoTarget {
    Lib,
    Bin(String),
    Test(String),
    LibTest,
    BinTest(String),
}
