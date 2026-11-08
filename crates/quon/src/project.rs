//! [`Project`]: a read-only view of a project's `quon.rs`, for tools
//! that drive Quon through [`crate::run`] and need to know what it
//! builds and where.

use crate::cmd;
use quon_core::config::RunSelection;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// An error from [`Project`]. Its `Display` gives the message with its
/// causes, as `quon` prints them.
pub struct Error(anyhow::Error);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for Error {}

fn err(e: impl Into<anyhow::Error>) -> Error {
    Error(e.into())
}

/// A run entry: one `q.run(..)` call in `quon.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Entry {
    /// `.name(..)`, which commands such as `quon build <name>` take.
    /// Only a project's single entry may have none.
    pub name: Option<String>,
    /// The `Package` or `Crate` declaration the binary belongs to: for
    /// a `Package`, the Cargo package name.
    pub package: String,
    /// The binary crate `quon run` starts.
    pub binary: String,
    /// The name of the target the entry builds for.
    pub target: String,
    /// `.meta(key, value)` pairs, sorted by key. Quon does not read
    /// them.
    pub meta: BTreeMap<String, String>,
}

/// A named explicit graph step and the outputs it exposes to tools.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Step {
    pub name: String,
    pub outputs: Vec<String>,
    pub meta: BTreeMap<String, String>,
}

/// A project's `quon.rs`, evaluated once. Loading builds nothing.
#[derive(Debug)]
pub struct Project {
    root: PathBuf,
    entries: Vec<Entry>,
    steps: Vec<Step>,
    graph: Option<quon_core::model::graph::BuildGraph>,
}

impl Project {
    /// Find `quon.rs` in `dir` or the nearest parent, as `quon` does,
    /// and evaluate it.
    pub fn load(dir: &Path) -> Result<Project, Error> {
        Self::load_with_profile(dir, "dev")
    }

    /// Evaluate with a selected profile, without executing project actions.
    /// Graph output queries then refer to exactly this configuration.
    pub fn load_with_profile(dir: &Path, profile: &str) -> Result<Project, Error> {
        let dir = std::path::absolute(dir).map_err(err)?;
        let mut root = quon_core::find_project_root(&dir).map_err(err)?;
        if quon_core::script_runner::cache::is_graph_script(&root.join("quon.rs")).map_err(err)? {
            root = root.canonicalize().map_err(err)?;
        }
        let layout = quon_core::BuildLayout::new(root.join("build"), "script-runner");
        let rustc = quon_core::RustcInfo::load_or_probe(&layout).map_err(err)?;
        let path = root.join(".quon-config");
        let file = if path.exists() {
            quon_core::config::load_override_file(&path).map_err(err)?
        } else {
            Default::default()
        };
        let overrides = quon_core::config::merge_overrides(
            file,
            quon_core::config::load_env_overrides(quon_core::config::DEFAULT_ENV_PREFIX),
        );
        let raw = quon_core::script_runner::compile_and_run_with(
            &root,
            layout.root(),
            &rustc,
            &quon_core::script_runner::Evaluation {
                profile: profile.into(),
                overrides,
            },
        )
        .map_err(err)?;
        let graph = raw.graph;
        let steps = graph
            .as_ref()
            .map(|graph| {
                graph
                    .steps
                    .iter()
                    .map(|(name, step)| Step {
                        name: name.clone(),
                        outputs: step.exports.keys().cloned().collect(),
                        meta: step.metadata.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let entries = raw
            .runs
            .into_iter()
            .map(|r| Entry {
                name: r.name,
                package: r.owner,
                binary: r.binary,
                target: r.target,
                meta: r.meta,
            })
            .collect();
        Ok(Project {
            root,
            entries,
            steps,
            graph,
        })
    }

    /// The directory holding `quon.rs`.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The run entries, in declaration order.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Explicit graph steps, sorted by name. Legacy projects return an empty slice.
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// Find an explicit graph step by its command-line name.
    pub fn step(&self, name: &str) -> Option<&Step> {
        self.steps.iter().find(|s| s.name == name)
    }

    /// Predict an exported path without building, running tools or connecting to hardware.
    /// The returned path may be missing or stale; it is not a freshness assertion.
    pub fn output_path(&self, step: &Step, output: &str) -> Result<PathBuf, Error> {
        let graph = self.graph.as_ref().ok_or_else(|| {
            err(anyhow::anyhow!(
                "this project does not declare explicit steps"
            ))
        })?;
        quon_core::graph::output_path(&self.root, graph, &step.name, output).map_err(err)
    }

    /// The entry named `name`.
    #[must_use]
    pub fn entry(&self, name: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.name.as_deref() == Some(name))
    }

    /// Where `quon build <entry> -p <profile>` writes `entry`'s binary,
    /// the file `quon run` starts. It reads the overrides in
    /// `.quon-config` and `QUON_*` variables as `quon` does, and builds
    /// nothing, so the file may be missing or stale.
    pub fn artifact(&self, entry: &Entry, profile: &str) -> Result<PathBuf, Error> {
        let selection = match &entry.name {
            Some(name) => RunSelection::Named(name.clone()),
            None => RunSelection::Only,
        };
        let ctx =
            cmd::build_context(&self.root, Some(profile), None, None, &selection).map_err(Error)?;
        quon_core::run::run_binary_path(&ctx.ctx, &ctx.model, &ctx.resolved).map_err(err)
    }
}
