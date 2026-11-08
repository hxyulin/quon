use super::{Shared, check_graph, valid_output};
use quon_model::graph::{ActionKind, Artifact, OutputKind, Value};
use std::path::Path;
use std::time::Duration;

/// A tracked file reference. Its producer need not have executed yet.
#[derive(Debug, Clone)]
pub struct File {
    pub(crate) state: Shared,
    pub(crate) artifact: Artifact,
}

impl File {
    pub(crate) fn new(state: &Shared, artifact: Artifact) -> Self {
        Self {
            state: state.clone(),
            artifact,
        }
    }
}

/// An executable file and whether it can run on the build host.
#[derive(Debug, Clone)]
pub struct Executable {
    pub(crate) file: File,
    pub(crate) host: bool,
    pub(crate) target: Option<String>,
}

impl Executable {
    pub(crate) fn host(file: File) -> Self {
        Self {
            file,
            host: true,
            target: None,
        }
    }
    /// Refer to the executable as a file input, for packaging or a runner.
    pub fn file(&self) -> &File {
        &self.file
    }
    /// The compilation target, or `None` for a host executable.
    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }
}

/// A directory produced by one action.
#[derive(Debug, Clone)]
pub struct Directory {
    pub(crate) file: File,
}

impl Directory {
    /// The directory as an input reference. Its complete tree participates in freshness.
    pub fn file(&self) -> &File {
        &self.file
    }
}

/// A graph action handle.
#[derive(Debug, Clone)]
pub struct Action {
    pub(crate) state: Shared,
    pub(crate) id: usize,
}

impl Action {
    pub(crate) fn output(&self, name: impl Into<String>) -> File {
        File::new(
            &self.state,
            Artifact::Output {
                action: self.id,
                name: name.into(),
            },
        )
    }

    /// Add an ordering prerequisite. File inputs should still be passed explicitly.
    pub fn depends_on(&mut self, dependency: impl Into<Dependency>) -> &mut Self {
        let dep = dependency.into();
        check_graph(&self.state, dep.state());
        let mut state = self.state.borrow_mut();
        match dep {
            Dependency::Action(a) => {
                state.graph.actions[self.id].dependencies.insert(a.id);
            }
            Dependency::File(File {
                artifact: Artifact::Output { action, .. },
                ..
            }) => {
                state.graph.actions[self.id].dependencies.insert(action);
            }
            Dependency::File(_) => state.errors.push(
                "an ordering dependency must have a producer; pass source files as inputs".into(),
            ),
            Dependency::Step(_) => state
                .errors
                .push("actions depend on actions or artifacts; group actions with a step".into()),
        }
        drop(state);
        self
    }
}

/// A process configured during graph construction.
#[derive(Debug, Clone)]
pub struct Run {
    pub(crate) action: Action,
}

impl Run {
    /// Track an input read implicitly by the tool, without adding an argument.
    pub fn input_file(&mut self, file: &File) -> &mut Self {
        check_graph(&self.action.state, &file.state);
        self.edit(|p| p.inputs.push(file.artifact.clone()));
        self
    }
    fn edit(&self, f: impl FnOnce(&mut quon_model::graph::Process)) {
        let mut state = self.action.state.borrow_mut();
        let ActionKind::Process(process) = &mut state.graph.actions[self.action.id].recipe else {
            unreachable!("Run handles only refer to process actions")
        };
        f(process);
    }

    /// Append a literal argument.
    pub fn arg(&mut self, arg: impl Into<String>) -> &mut Self {
        self.edit(|p| p.args.push(Value::Literal(arg.into())));
        self
    }
    /// Append literal arguments in their supplied order.
    pub fn args<S: Into<String>>(&mut self, args: impl IntoIterator<Item = S>) -> &mut Self {
        self.edit(|p| {
            p.args
                .extend(args.into_iter().map(|s| Value::Literal(s.into())))
        });
        self
    }
    /// Append an input's eventual path, adding its producer dependency.
    pub fn arg_file(&mut self, file: &File) -> &mut Self {
        check_graph(&self.action.state, &file.state);
        self.edit(|p| p.args.push(Value::Input(file.artifact.clone())));
        self
    }
    /// Set a literal environment value.
    pub fn env(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.edit(|p| {
            p.env.insert(key.into(), Value::Literal(value.into()));
        });
        self
    }
    /// Set an environment value to an input's eventual path.
    pub fn env_file(&mut self, key: impl Into<String>, file: &File) -> &mut Self {
        check_graph(&self.action.state, &file.state);
        self.edit(|p| {
            p.env
                .insert(key.into(), Value::Input(file.artifact.clone()));
        });
        self
    }
    fn output(&self, name: String, kind: OutputKind) -> File {
        if !valid_output(&name) {
            self.action.state.borrow_mut().errors.push(format!(
                "output '{name}' must be a non-empty relative path without '..'"
            ));
        }
        let mut duplicate = false;
        self.edit(|p| {
            duplicate = p.outputs.insert(name.clone(), kind).is_some();
        });
        if duplicate {
            self.action
                .state
                .borrow_mut()
                .errors
                .push(format!("output '{name}' is declared twice"));
        }
        self.action.output(name)
    }
    /// Declare a file output and append its path as an argument.
    pub fn output_arg(&mut self, name: impl Into<String>) -> File {
        let name = name.into();
        let file = self.output(name.clone(), OutputKind::File);
        self.edit(|p| p.args.push(Value::Output(name)));
        file
    }
    /// Declare a directory output and append its path as an argument.
    pub fn output_directory_arg(&mut self, name: impl Into<String>) -> Directory {
        let name = name.into();
        let file = self.output(name.clone(), OutputKind::Directory);
        self.edit(|p| p.args.push(Value::Output(name)));
        Directory { file }
    }
    /// Declare a host executable output and append its path as an argument.
    pub fn output_executable_arg(&mut self, name: impl Into<String>) -> Executable {
        let name = name.into();
        let file = self.output(name.clone(), OutputKind::Executable);
        self.edit(|p| p.args.push(Value::Output(name)));
        Executable::host(file)
    }
    /// Declare a file output and supply its path through an environment variable.
    pub fn output_env(&mut self, key: impl Into<String>, name: impl Into<String>) -> File {
        let name = name.into();
        let file = self.output(name.clone(), OutputKind::File);
        self.edit(|p| {
            p.env.insert(key.into(), Value::Output(name));
        });
        file
    }
    /// Opt into reuse when the tool, arguments, environment, inputs and outputs match.
    /// The process must declare everything it reads and must produce every output.
    pub fn cacheable(&mut self) -> &mut Self {
        self.edit(|p| p.cacheable = true);
        self
    }
    /// Require this exit status, rather than the usual zero.
    pub fn success_exit_code(&mut self, code: i32) -> &mut Self {
        self.edit(|p| p.success_exit_code = code);
        self
    }
    /// Kill the process if it runs longer than this duration.
    pub fn timeout(&mut self, timeout: Duration) -> &mut Self {
        self.edit(|p| p.timeout_secs = Some(timeout.as_secs()));
        self
    }
    /// Add an ordering prerequisite independent of arguments and environment.
    pub fn depends_on(&mut self, dependency: impl Into<Dependency>) -> &mut Self {
        self.action.depends_on(dependency);
        self
    }
}

/// A directory assembled from explicitly mapped source or generated files.
#[derive(Debug, Clone)]
pub struct DirectoryBuilder {
    pub(crate) action: Action,
}

impl DirectoryBuilder {
    /// Copy a tracked source or generated tree beneath a relative destination.
    pub fn add_directory(
        &mut self,
        directory: &Directory,
        destination: impl AsRef<Path>,
    ) -> &mut Self {
        self.add_file(directory.file(), destination)
    }
    /// Copy an input into a relative destination in the generated directory.
    pub fn add_file(&mut self, file: &File, destination: impl AsRef<Path>) -> &mut Self {
        check_graph(&self.action.state, &file.state);
        let destination = destination.as_ref().to_string_lossy().into_owned();
        let mut state = self.action.state.borrow_mut();
        if !valid_output(&destination) {
            state.errors.push(format!(
                "directory destination '{destination}' must be a relative path without '..'"
            ));
        }
        let ActionKind::Directory { entries } = &mut state.graph.actions[self.action.id].recipe
        else {
            unreachable!("DirectoryBuilder refers to a directory action")
        };
        if entries
            .insert(destination.clone(), file.artifact.clone())
            .is_some()
        {
            state.errors.push(format!(
                "directory destination '{destination}' is declared twice"
            ));
        }
        drop(state);
        self
    }
    /// Reference the assembled tree.
    pub fn directory(&self) -> Directory {
        Directory {
            file: self.action.output("directory"),
        }
    }
}

/// A named group of prerequisites and outputs, selectable from the command line.
#[derive(Debug, Clone)]
pub struct Step {
    pub(crate) state: Shared,
    pub(crate) name: String,
}

impl Step {
    /// Select an action, generated artifact, or another named step.
    pub fn depends_on(&mut self, dependency: impl Into<Dependency>) -> &mut Self {
        let dep = dependency.into();
        check_graph(&self.state, dep.state());
        let mut state = self.state.borrow_mut();
        let step = state
            .graph
            .steps
            .get_mut(&self.name)
            .expect("Step was registered");
        match dep {
            Dependency::Action(a) => {
                step.actions.insert(a.id);
            }
            Dependency::Step(s) => {
                step.steps.insert(s.name);
            }
            Dependency::File(File {
                artifact: Artifact::Output { action, .. },
                ..
            }) => {
                step.actions.insert(action);
            }
            Dependency::File(_) => state.errors.push(
                "a source file has no work to select; export it or pass it to an action".into(),
            ),
        }
        drop(state);
        self
    }
    /// Name a file for tools that inspect this step, also selecting its producer.
    pub fn export(&mut self, name: impl Into<String>, file: &File) -> &mut Self {
        check_graph(&self.state, &file.state);
        let mut state = self.state.borrow_mut();
        let step = state
            .graph
            .steps
            .get_mut(&self.name)
            .expect("Step was registered");
        if let Artifact::Output { action, .. } = &file.artifact {
            step.actions.insert(*action);
        }
        let name = name.into();
        if step
            .exports
            .insert(name.clone(), file.artifact.clone())
            .is_some()
        {
            state
                .errors
                .push(format!("step '{}' exports '{name}' twice", self.name));
        }
        drop(state);
        self
    }
    /// Attach project metadata. Quon does not interpret these values.
    pub fn meta(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.state
            .borrow_mut()
            .graph
            .steps
            .get_mut(&self.name)
            .expect("Step was registered")
            .metadata
            .insert(key.into(), value.into());
        self
    }
}

/// A prerequisite accepted by step and action builders.
#[derive(Debug, Clone)]
pub enum Dependency {
    Action(Action),
    File(File),
    Step(Step),
}

impl Dependency {
    fn state(&self) -> &Shared {
        match self {
            Self::Action(a) => &a.state,
            Self::File(f) => &f.state,
            Self::Step(s) => &s.state,
        }
    }
}
impl From<&Action> for Dependency {
    fn from(v: &Action) -> Self {
        Self::Action(v.clone())
    }
}
impl From<&Run> for Dependency {
    fn from(v: &Run) -> Self {
        Self::Action(v.action.clone())
    }
}
impl From<&File> for Dependency {
    fn from(v: &File) -> Self {
        Self::File(v.clone())
    }
}
impl From<&Executable> for Dependency {
    fn from(v: &Executable) -> Self {
        Self::File(v.file.clone())
    }
}
impl From<&Directory> for Dependency {
    fn from(v: &Directory) -> Self {
        Self::File(v.file.clone())
    }
}
impl From<&Step> for Dependency {
    fn from(v: &Step) -> Self {
        Self::Step(v.clone())
    }
}
