//! Rust rules backed by Quon's existing Cargo and direct compiler pipelines.

use super::{Action, Build, Dependency, Executable, File, check_graph, request};
use crate::{ConfigError, Package, Profile, Quon, Result, Target};
use quon_model::graph::{ActionKind, RustOperation};
use quon_model::script_protocol::{ScriptReply, ScriptRequest};
use std::collections::BTreeMap;

/// Cargo workspace metadata, read again on each invocation.
#[derive(Debug, Clone)]
pub struct Workspace {
    dir: String,
    members: Vec<quon_model::WorkspaceMember>,
}

/// Selected root packages. One `build` call resolves these roots together.
#[derive(Debug, Clone)]
pub struct Packages {
    dir: String,
    names: Vec<String>,
}

impl Workspace {
    /// Sorted workspace members, for project-specific discovery rules.
    pub fn members(&self) -> &[quon_model::WorkspaceMember] {
        &self.members
    }
    /// Select one package as a resolution root.
    pub fn package(&self, name: impl Into<String>) -> Result<Packages> {
        self.packages([name.into()])
    }
    /// Select several packages whose features should resolve together.
    pub fn packages<S: AsRef<str>>(&self, names: impl IntoIterator<Item = S>) -> Result<Packages> {
        let mut roots = Vec::new();
        for name in names {
            let name = name.as_ref();
            if !self.members.iter().any(|m| m.name == name) {
                return Err(ConfigError::new(format!(
                    "package '{name}' is not a member of {}",
                    self.dir
                )));
            }
            roots.push(name.to_string());
        }
        roots.sort();
        roots.dedup();
        if roots.is_empty() {
            return Err(ConfigError::new(
                "a Rust build needs at least one root package",
            ));
        }
        Ok(Packages {
            dir: self.dir.clone(),
            names: roots,
        })
    }
}

/// Read a workspace's members through Quon's manifest loader.
pub fn workspace(b: &mut Build, dir: impl Into<String>) -> Result<Workspace> {
    let dir = dir.into();
    if !b.connected {
        return Err(ConfigError::new(
            "workspace metadata needs a running Quon invocation",
        ));
    }
    let ScriptReply::Members(members) = request(&ScriptRequest::Members { dir: dir.clone() })?
    else {
        return Err(ConfigError::new("unexpected workspace metadata reply"));
    };
    Ok(Workspace { dir, members })
}

/// Select the invocation's profile without assigning targets or runners.
pub fn standard_profile(b: &Build) -> Profile {
    match b.profile_name() {
        "dev" => Profile::dev(),
        "release" => Profile::release(),
        name => Profile::new(name),
    }
}

/// Settings for one independent feature resolution and its compilation units.
#[derive(Debug, Clone)]
pub struct Rust {
    packages: Packages,
    target: Target,
    profile: Profile,
    features: Vec<String>,
    flags: Vec<String>,
    env: BTreeMap<String, String>,
    env_files: BTreeMap<String, File>,
}

impl Rust {
    /// Build these roots together, on the host with the dev profile by default.
    pub fn new(packages: Packages) -> Self {
        Self {
            packages,
            target: Target::host(),
            profile: Profile::dev(),
            features: Vec::new(),
            flags: Vec::new(),
            env: BTreeMap::new(),
            env_files: BTreeMap::new(),
        }
    }
    /// Target settings apply to the entire target dependency closure.
    pub fn target(mut self, target: Target) -> Self {
        self.target = target;
        self
    }
    /// Compiler settings for this build, independent of command selection.
    pub fn profile(mut self, profile: Profile) -> Self {
        self.profile = profile;
        self
    }
    /// Features enabled on each selected root.
    pub fn features<S: Into<String>>(mut self, features: impl IntoIterator<Item = S>) -> Self {
        self.features.extend(features.into_iter().map(Into::into));
        self
    }
    /// Compiler flag for the root packages' outputs, excluding their dependencies.
    pub fn root_rustc_flag(mut self, flag: impl Into<String>) -> Self {
        self.flags.push(flag.into());
        self
    }
    /// Environment for this compilation domain, including build scripts and dependencies.
    pub fn compile_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }
    /// Environment containing a tracked file path, building its producer first.
    pub fn compile_env_file(mut self, key: impl Into<String>, file: &File) -> Self {
        self.env_files.insert(key.into(), file.clone());
        self
    }
}

/// Outputs and analysis recipes of one Rust build declaration.
#[derive(Debug, Clone)]
pub struct RustBuild {
    action: Action,
    spec: Rust,
    raw: quon_model::RawBuildModel,
}

/// A named executable declared with `[[test]]` and `harness = false`.
#[derive(Debug, Clone)]
pub struct IntegrationExecutable {
    pub name: String,
    pub executable: Executable,
}

impl RustBuild {
    /// Reference a binary by Cargo target name. The executor validates the selection.
    pub fn bin(&self, name: impl Into<String>) -> Executable {
        executable(
            self.action.output(format!("bin:{}", name.into())),
            &self.spec.target,
        )
    }

    /// Construct a build action for integration images and return explicit outputs.
    /// This does not attach a runner or select the images for any named step.
    pub fn integration_tests(&self, b: &mut Build) -> Result<Vec<IntegrationExecutable>> {
        check_graph(&b.state, &self.action.state);
        let action = register(
            b,
            format!("{}/integration", self.action_name()),
            self.spec.clone(),
            RustOperation::IntegrationTests,
        )?
        .action;
        let mut outputs = Vec::new();
        for package in &self.spec.packages.names {
            let ScriptReply::IntegrationTargets(names) =
                request(&ScriptRequest::IntegrationTargets {
                    dir: self.spec.packages.dir.clone(),
                    package: package.clone(),
                })?
            else {
                return Err(ConfigError::new("unexpected integration target reply"));
            };
            for name in names {
                outputs.push(IntegrationExecutable {
                    name: name.clone(),
                    executable: executable(
                        action.output(format!("test:{package}:{name}")),
                        &self.spec.target,
                    ),
                });
            }
        }
        Ok(outputs)
    }
    fn action_name(&self) -> String {
        self.action.state.borrow().graph.actions[self.action.id]
            .name
            .clone()
    }
}

fn executable(file: File, target: &Target) -> Executable {
    use crate::target::TargetKind;
    let target = match &target.kind {
        TargetKind::Host => None,
        TargetKind::Builtin(triple) => Some(triple.clone()),
        TargetKind::Spec { path, .. } => Some(path.clone()),
    };
    Executable {
        file,
        host: target.is_none(),
        target,
    }
}

/// Register a package build. Separate calls never unify root features with each other.
pub fn build(b: &mut Build, name: impl Into<String>, spec: Rust) -> Result<RustBuild> {
    register(b, name.into(), spec, RustOperation::Build)
}

/// A host test suite, with separately selectable analysis of its compilation units.
#[derive(Debug, Clone)]
pub struct HostTests {
    build: RustBuild,
}

impl HostTests {
    /// Check this suite's compilation units without running tests or doctests.
    pub fn check(&self, b: &mut Build) -> Result<Action> {
        check(b, &self.build)
    }
    /// Lint this suite's compilation units without running tests or doctests.
    pub fn clippy(&self, b: &mut Build) -> Result<Action> {
        clippy(b, &self.build)
    }
}

impl From<&HostTests> for Dependency {
    fn from(tests: &HostTests) -> Self {
        Self::from(&tests.build.action)
    }
}

/// Register the selected packages' enabled host tests and doctests, including execution.
pub fn host_tests(b: &mut Build, name: impl Into<String>, spec: Rust) -> Result<HostTests> {
    if !matches!(spec.target.kind, crate::target::TargetKind::Host) {
        return Err(ConfigError::new("host_tests requires Target::host()"));
    }
    Ok(HostTests {
        build: register(b, name.into(), spec, RustOperation::HostTests)?,
    })
}

/// Register analysis of this Rust build without packaging or executing its consumers.
pub fn check(b: &mut Build, build: &RustBuild) -> Result<Action> {
    analysis(b, build, RustOperation::Check, "check")
}
/// Register Clippy analysis of this Rust build, including its test code.
pub fn clippy(b: &mut Build, build: &RustBuild) -> Result<Action> {
    analysis(b, build, RustOperation::Clippy, "clippy")
}

fn analysis(
    b: &mut Build,
    build: &RustBuild,
    operation: RustOperation,
    suffix: &str,
) -> Result<Action> {
    check_graph(&b.state, &build.action.state);
    let env = build
        .spec
        .env_files
        .iter()
        .map(|(key, file)| (key.clone(), file.artifact.clone()))
        .collect();
    Ok(b.add_action(
        format!("{}/{suffix}", build.action_name()),
        ActionKind::Rust {
            model: Box::new(build.raw.clone()),
            profile: build.spec.profile.name.clone(),
            operation,
            env,
        },
    ))
}

fn register(
    b: &mut Build,
    name: String,
    spec: Rust,
    operation: RustOperation,
) -> Result<RustBuild> {
    if spec.profile.runner.is_some() || spec.profile.test_runner.is_some() {
        return Err(ConfigError::new(
            "explicit graph profiles hold compiler settings; declare execution with a process or runner action",
        ));
    }
    let mut q = Quon::new();
    q.project("build", "0.0.0");
    q.cargo_workspace(&spec.packages.dir);
    q.default_target(&spec.target);
    q.add(spec.profile.clone());
    for (key, value) in &spec.env {
        q.env(key, value);
    }
    for package in &spec.packages.names {
        if operation == RustOperation::HostTests {
            if spec.features.is_empty() {
                q.host_tests().package(package);
            } else {
                q.host_tests()
                    .package_with_features(package, spec.features.clone());
            }
        } else {
            let mut root = Package::new(package).features(spec.features.clone());
            for flag in &spec.flags {
                root = root.rustc_flag(flag);
            }
            q.add(root);
        }
    }
    let raw = q.into_raw()?;
    let mut env = BTreeMap::new();
    for (key, file) in &spec.env_files {
        check_graph(&b.state, &file.state);
        env.insert(key.clone(), file.artifact.clone());
    }
    let action = b.add_action(
        name,
        ActionKind::Rust {
            model: Box::new(raw.clone()),
            profile: spec.profile.name.clone(),
            operation,
            env,
        },
    );
    Ok(RustBuild { action, spec, raw })
}
