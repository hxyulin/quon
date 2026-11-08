//! Explicit graph construction: artifacts, actions and named steps.
//!
//! Handles own a reference to the graph under construction, so adding a step or
//! configuring a process does not keep `Build` borrowed. `into_raw` freezes it.

mod handles;
pub mod qemu;
pub mod runner;
pub mod rust;

pub use handles::{Action, Dependency, Directory, DirectoryBuilder, Executable, File, Run, Step};

use crate::{ConfigError, Quon, Result};
use quon_model::graph::{ActionKind, Artifact, BuildGraph};
use quon_model::script_protocol::{BuildContext, REQUEST_PREFIX, ScriptReply, ScriptRequest};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

pub(crate) type Shared = Rc<RefCell<State>>;

#[derive(Debug, Default)]
pub(crate) struct State {
    graph: BuildGraph,
    errors: Vec<String>,
}

/// A source file and its path relative to a requested directory.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub source: File,
    pub relative_path: PathBuf,
}

/// A graph under construction. Its actions execute only after a step is requested.
#[derive(Debug)]
pub struct Build {
    state: Shared,
    context: BuildContext,
    connected: bool,
}

impl Build {
    /// Construct an offline graph rooted at `root`, with the dev profile selected.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            state: Rc::new(RefCell::new(State::default())),
            context: BuildContext {
                root: root.into(),
                profile: "dev".into(),
            },
            connected: false,
        }
    }

    /// Connect to the Quon invocation that is evaluating this script.
    pub fn connected() -> Result<Self> {
        let ScriptReply::BuildContext(context) = request(&ScriptRequest::BuildContext)? else {
            return Err(ConfigError::new(
                "Quon returned an unexpected build context reply",
            ));
        };
        Ok(Self {
            state: Rc::new(RefCell::new(State::default())),
            context,
            connected: true,
        })
    }

    /// Absolute project root, independent of the command's working directory.
    pub fn root(&self) -> &Path {
        &self.context.root
    }

    /// Profile selected by this invocation. Rules choose whether to use it.
    pub fn profile_name(&self) -> &str {
        &self.context.profile
    }

    /// A source file relative to the project root. This does not read the file.
    pub fn file(&self, path: impl Into<PathBuf>) -> File {
        File::new(&self.state, Artifact::Source { path: path.into() })
    }

    /// A source directory whose full membership and contents are tracked by consumers.
    pub fn directory(&self, path: impl Into<PathBuf>) -> Directory {
        Directory {
            file: self.file(path),
        }
    }

    /// A host program resolved on PATH when a reachable action needs it.
    pub fn program(&self, name: impl Into<String>) -> Executable {
        Executable::host(File::new(
            &self.state,
            Artifact::Program { name: name.into() },
        ))
    }

    /// Read a directory recursively in sorted order, recording files as source inputs.
    ///
    /// The script runs again on every invocation, so additions and removals change
    /// the graph. Symlinks are rejected rather than silently following external trees.
    pub fn files_under(&self, directory: impl AsRef<Path>) -> Result<Vec<SourceFile>> {
        fn walk(b: &Build, base: &Path, dir: &Path, out: &mut Vec<SourceFile>) -> Result<()> {
            let entries = std::fs::read_dir(b.root().join(dir))
                .map_err(|e| ConfigError::new(format!("reading {}: {e}", dir.display())))?;
            for entry in entries {
                let entry = entry
                    .map_err(|e| ConfigError::new(format!("reading {}: {e}", dir.display())))?;
                let path = dir.join(entry.file_name());
                let kind = entry
                    .file_type()
                    .map_err(|e| ConfigError::new(format!("reading {}: {e}", path.display())))?;
                if kind.is_dir() {
                    walk(b, base, &path, out)?;
                } else if kind.is_file() {
                    out.push(SourceFile {
                        source: b.file(&path),
                        relative_path: path
                            .strip_prefix(base)
                            .expect("walk stays below base")
                            .to_path_buf(),
                    });
                } else {
                    return Err(ConfigError::new(format!(
                        "{} is not a regular file or directory",
                        path.display()
                    )));
                }
            }
            Ok(())
        }
        let base = directory.as_ref();
        let mut files = Vec::new();
        walk(self, base, base, &mut files)?;
        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(files)
    }

    /// Register a process. It always runs when requested unless marked cacheable.
    pub fn add_run(&mut self, name: impl Into<String>, tool: &Executable) -> Run {
        check_graph(&self.state, &tool.file.state);
        if !tool.host {
            self.state.borrow_mut().errors.push("a cross-compiled executable cannot run on the host; pass it to a runner or host tool".into());
        }
        let action = self.add_action(
            name,
            ActionKind::Process(quon_model::graph::Process {
                tool: tool.file.artifact.clone(),
                inputs: Vec::new(),
                args: Vec::new(),
                env: BTreeMap::new(),
                outputs: BTreeMap::new(),
                cacheable: false,
                success_exit_code: 0,
                timeout_secs: None,
            }),
        );
        Run { action }
    }

    /// Register a file written from bytes during execution.
    pub fn add_write(
        &mut self,
        name: impl Into<String>,
        output: impl Into<String>,
        bytes: impl Into<Vec<u8>>,
    ) -> File {
        let output = output.into();
        self.output_name(&output);
        self.add_action(
            name,
            ActionKind::Write {
                name: output.clone(),
                bytes: bytes.into(),
            },
        )
        .output(output)
    }

    /// Construct a directory from explicitly mapped inputs.
    pub fn add_directory(&mut self, name: impl Into<String>) -> DirectoryBuilder {
        DirectoryBuilder {
            action: self.add_action(
                name,
                ActionKind::Directory {
                    entries: BTreeMap::new(),
                },
            ),
        }
    }

    /// Register a pinned download; it is fetched only when reachable.
    pub fn add_download(&mut self, download: crate::Download) -> File {
        let name = download.name.clone();
        self.add_action(
            name.clone(),
            ActionKind::Download(quon_model::DownloadDef {
                name,
                url: download.url,
                sha256: download.sha256,
                span: None,
            }),
        )
        .output("file")
    }

    /// Get or create a named step. Repeated calls add to the same group.
    pub fn step(&mut self, name: impl Into<String>) -> Step {
        let name = name.into();
        if name.is_empty() {
            self.state
                .borrow_mut()
                .errors
                .push("step name cannot be empty".into());
        }
        self.state
            .borrow_mut()
            .graph
            .steps
            .entry(name.clone())
            .or_default();
        Step {
            state: self.state.clone(),
            name,
        }
    }

    /// Select the step used when `quon build` names none.
    pub fn default_step(&mut self, step: &Step) {
        check_graph(&self.state, &step.state);
        self.state.borrow_mut().graph.default_step = Some(step.name.clone());
    }

    /// Resolve existing Quon options and presets and register their Rust source.
    ///
    /// Resolution uses the invocation's config file and environment overrides.
    /// Keeping this in the parent process uses the same option semantics as legacy scripts.
    pub fn add_config_source(
        &mut self,
        name: impl Into<String>,
        options: Quon,
        profile: &str,
    ) -> Result<File> {
        if !self.connected {
            return Err(ConfigError::new(
                "config resolution needs a running Quon invocation",
            ));
        }
        let model = options.into_raw()?;
        let ScriptReply::ConfigSource(source) = request(&ScriptRequest::ConfigSource {
            model: Box::new(model),
            profile: profile.into(),
        })?
        else {
            return Err(ConfigError::new(
                "Quon returned an unexpected config source reply",
            ));
        };
        Ok(self.add_write(name, "config.rs", source.into_bytes()))
    }

    /// Freeze this graph, collecting construction errors before it can execute.
    pub fn into_raw(self) -> Result<quon_model::RawBuildModel> {
        let state = self.state.borrow();
        if !state.errors.is_empty() {
            return Err(ConfigError::new(state.errors.join("\n")));
        }
        Ok(quon_model::RawBuildModel {
            graph: Some(state.graph.clone()),
            ..Default::default()
        })
    }

    /// Emit the graph over the script protocol.
    pub fn emit(self) -> Result<()> {
        let raw = self.into_raw()?;
        serde_json::to_writer(std::io::stdout().lock(), &raw)
            .map_err(|e| ConfigError::new(format!("writing build graph: {e}")))
    }

    pub(crate) fn add_action(&mut self, name: impl Into<String>, recipe: ActionKind) -> Action {
        let name = name.into();
        let mut state = self.state.borrow_mut();
        if name.is_empty() || state.graph.actions.iter().any(|a| a.name == name) {
            state.errors.push(format!(
                "action name '{name}' is empty or declared more than once"
            ));
        }
        let id = state.graph.actions.len();
        state.graph.actions.push(quon_model::graph::Action {
            name,
            recipe,
            dependencies: BTreeSet::new(),
        });
        Action {
            state: self.state.clone(),
            id,
        }
    }

    fn output_name(&self, name: &str) {
        if !valid_output(name) {
            self.state.borrow_mut().errors.push(format!(
                "output '{name}' must be a non-empty relative path without '..'"
            ));
        }
    }
}

pub(crate) fn valid_output(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && Path::new(name)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

pub(crate) fn check_graph(target: &Shared, source: &Shared) {
    if !Rc::ptr_eq(target, source) {
        target
            .borrow_mut()
            .errors
            .push("a dependency belongs to a different Build".into());
    }
}

pub(crate) fn request(request: &ScriptRequest) -> Result<ScriptReply> {
    let mut out = std::io::stdout().lock();
    write!(out, "{REQUEST_PREFIX}")
        .and_then(|()| serde_json::to_writer(&mut out, request).map_err(std::io::Error::other))
        .and_then(|()| writeln!(out))
        .and_then(|()| out.flush())
        .map_err(|e| ConfigError::new(format!("asking Quon: {e}")))?;
    drop(out);
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| ConfigError::new(format!("reading Quon's reply: {e}")))?;
    let reply: ScriptReply = serde_json::from_str(&line)
        .map_err(|e| ConfigError::new(format!("reading Quon's reply: {e}")))?;
    match reply {
        ScriptReply::Error(message) => Err(ConfigError::new(message)),
        reply => Ok(reply),
    }
}
