//! Serializable actions and artifacts constructed by a `quon.rs` build function.

use crate::{DownloadDef, RawBuildModel};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// A source path or one named output of an action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Artifact {
    Program { name: String },
    Source { path: PathBuf },
    Output { action: usize, name: String },
}

/// An argument or environment value whose paths remain deferred until execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Value {
    Literal(String),
    Input(Artifact),
    Output(String),
}

/// The shape of an action's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    File,
    Directory,
    Executable,
}

/// A process with explicit file arguments, environment and output slots.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Process {
    pub tool: Artifact,
    #[serde(default)]
    pub inputs: Vec<Artifact>,
    pub args: Vec<Value>,
    pub env: BTreeMap<String, Value>,
    pub outputs: BTreeMap<String, OutputKind>,
    pub cacheable: bool,
    pub success_exit_code: i32,
    pub timeout_secs: Option<u64>,
}

/// A compiler operation over one independently resolved set of package roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RustOperation {
    Build,
    IntegrationTests,
    HostTests,
    Check,
    Clippy,
}

/// One recipe. Domain-specific rules expand into these graph nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionKind {
    Process(Process),
    Write {
        name: String,
        bytes: Vec<u8>,
    },
    Directory {
        entries: BTreeMap<String, Artifact>,
    },
    Download(DownloadDef),
    Rust {
        model: Box<RawBuildModel>,
        profile: String,
        operation: RustOperation,
        env: BTreeMap<String, Artifact>,
    },
    Runner {
        plugin: String,
        settings: BTreeMap<String, serde_json::Value>,
        binary: Artifact,
        /// JSON pointers into settings whose values are deferred artifact paths.
        file_settings: BTreeMap<String, Artifact>,
        target: Option<String>,
        timeout_secs: Option<u64>,
    },
}

/// An action and additional prerequisites that do not supply an argument.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub name: String,
    pub recipe: ActionKind,
    pub dependencies: BTreeSet<usize>,
}

impl Action {
    /// Explicit prerequisites plus producers of every artifact consumed by this action.
    pub fn dependencies(&self) -> BTreeSet<usize> {
        let mut dependencies = self.dependencies.clone();
        for artifact in self.inputs() {
            if let Artifact::Output { action, .. } = artifact {
                dependencies.insert(*action);
            }
        }
        dependencies
    }

    /// File references consumed by the recipe, including its executable.
    pub fn inputs(&self) -> Vec<&Artifact> {
        match &self.recipe {
            ActionKind::Process(p) => std::iter::once(&p.tool)
                .chain(p.inputs.iter())
                .chain(p.args.iter().chain(p.env.values()).filter_map(|v| match v {
                    Value::Input(a) => Some(a),
                    _ => None,
                }))
                .collect(),
            ActionKind::Directory { entries } => entries.values().collect(),
            ActionKind::Rust { env, .. } => env.values().collect(),
            ActionKind::Runner {
                binary,
                file_settings,
                ..
            } => std::iter::once(binary)
                .chain(file_settings.values())
                .collect(),
            ActionKind::Write { .. } | ActionKind::Download(_) => Vec::new(),
        }
    }
}

/// A user-selectable group. Exports also select their producers.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Step {
    pub actions: BTreeSet<usize>,
    pub steps: BTreeSet<String>,
    pub exports: BTreeMap<String, Artifact>,
    pub metadata: BTreeMap<String, String>,
}

/// The graph emitted by the script. Action indices are local to this graph.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BuildGraph {
    pub actions: Vec<Action>,
    pub steps: BTreeMap<String, Step>,
    pub default_step: Option<String>,
}
