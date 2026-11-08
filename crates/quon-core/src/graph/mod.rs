//! Execution of explicit build graphs, with Rust rules delegated to the existing backend.

mod execution;
mod files;

use crate::{BuildLayout, CacheLock, Error, Result, RustcInfo};
use quon_model::graph::{ActionKind, Artifact, BuildGraph};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Invocation settings for graph execution. Named steps determine all selected work.
#[derive(Clone, Default)]
pub struct Options {
    pub jobs: Option<usize>,
    pub verbose: bool,
    pub color: bool,
    pub no_build: bool,
    pub extra_args: Vec<String>,
    pub filter: Option<String>,
    pub lint_args: Vec<String>,
    pub runners: crate::run::Runners,
    pub gdb: bool,
    pub timeout_secs: Option<u64>,
    pub boot_mode: Option<quon_model::BootMode>,
}

/// Produced artifacts, addressable by action index and output name.
pub type Outputs = BTreeMap<(usize, String), PathBuf>;

/// Predict a named export without executing project actions. The file may be unbuilt.
pub fn output_path(root: &Path, graph: &BuildGraph, step: &str, export: &str) -> Result<PathBuf> {
    let artifact = graph
        .steps
        .get(step)
        .and_then(|s| s.exports.get(export))
        .ok_or_else(|| Error::Config(format!("step '{step}' has no export '{export}'")))?;
    let mut outputs = Outputs::new();
    for id in plan(graph, Some(step))? {
        outputs.extend(execution::predict_action(root, graph, id)?);
    }
    files::resolve(root, artifact, &outputs)
}

/// Write an analyzer project for the Rust rules reachable from a step.
/// Literal generated files are materialized; tools, compilation and runners do not run.
pub fn configure(
    root: &Path,
    graph: &BuildGraph,
    requested: Option<&str>,
    output: Option<&Path>,
) -> Result<()> {
    let order = plan(graph, requested)?;
    let layout = BuildLayout::new(root.join("build"), "graph");
    let _lock = CacheLock::acquire(&layout)?;
    let rustc = Arc::new(RustcInfo::load_or_probe(&layout)?);
    let mut outputs = Outputs::new();
    let mut project = serde_json::json!({ "crates": [], "sysroot": rustc.sysroot });
    let mut domains = BTreeSet::new();
    for id in order {
        if matches!(graph.actions[id].recipe, ActionKind::Write { .. }) {
            outputs.extend(execution::execute_action(
                root,
                graph,
                id,
                &outputs,
                &Options::default(),
                &rustc,
            )?);
        } else {
            outputs.extend(execution::predict_action(root, graph, id)?);
        }
        if let ActionKind::Rust {
            model,
            profile,
            operation,
            env,
        } = &graph.actions[id].recipe
        {
            let (ctx, model, resolved) =
                execution::prepare_rust(root, model, profile, *operation, env, &outputs, &rustc)?;
            if !domains.insert(ctx.layout.root().to_path_buf()) {
                continue;
            }
            let path = ctx.layout.root().join("rust-project.json");
            crate::configure(&ctx, &model, &resolved, Some(&path))?;
            let mut domain: serde_json::Value =
                serde_json::from_slice(&files::io(&path, std::fs::read(&path))?)
                    .map_err(|e| Error::Config(format!("reading {}: {e}", path.display())))?;
            let offset = project["crates"]
                .as_array()
                .expect("project crates array")
                .len();
            let mut crates = domain["crates"]
                .as_array_mut()
                .expect("configure emits a crates array")
                .clone();
            for entry in &mut crates {
                for dep in entry["deps"].as_array_mut().into_iter().flatten() {
                    if let Some(index) = dep["crate"].as_u64() {
                        dep["crate"] = serde_json::json!(index + offset as u64);
                    }
                }
                if let Some(dirs) = entry["source"]["include_dirs"].as_array_mut() {
                    for artifact in env.values() {
                        let path = files::resolve(root, artifact, &outputs)?;
                        if let Some(parent) = path.parent() {
                            dirs.push(serde_json::json!(parent));
                        }
                    }
                }
            }
            project["crates"]
                .as_array_mut()
                .expect("project crates array")
                .extend(crates);
            if let Some(source) = domain.get("sysroot_src") {
                project["sysroot_src"] = source.clone();
            }
        }
    }
    let path = output
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join("rust-project.json"));
    if let Some(parent) = path.parent() {
        files::io(parent, std::fs::create_dir_all(parent))?;
    }
    let bytes = serde_json::to_vec_pretty(&project)
        .map_err(|e| Error::Config(format!("writing analyzer project: {e}")))?;
    files::io(&path, std::fs::write(&path, bytes))
}

/// Selected actions in dependency order, rejecting cycles and dangling references.
pub fn plan(graph: &BuildGraph, requested: Option<&str>) -> Result<Vec<usize>> {
    fn action(
        graph: &BuildGraph,
        id: usize,
        visiting: &mut BTreeSet<usize>,
        done: &mut BTreeSet<usize>,
        order: &mut Vec<usize>,
    ) -> Result<()> {
        if done.contains(&id) {
            return Ok(());
        }
        let node = graph
            .actions
            .get(id)
            .ok_or_else(|| Error::Config(format!("unknown graph action {id}")))?;
        if !visiting.insert(id) {
            return Err(Error::Config(format!(
                "action dependency cycle at '{}'",
                node.name
            )));
        }
        for dep in node.dependencies() {
            action(graph, dep, visiting, done, order)?;
        }
        visiting.remove(&id);
        done.insert(id);
        order.push(id);
        Ok(())
    }
    fn step(
        graph: &BuildGraph,
        name: &str,
        visiting: &mut BTreeSet<String>,
        roots: &mut BTreeSet<usize>,
    ) -> Result<()> {
        if !visiting.insert(name.to_string()) {
            return Err(Error::Config(format!("step dependency cycle at '{name}'")));
        }
        let node = graph.steps.get(name).ok_or_else(|| {
            Error::Config(format!(
                "unknown step '{name}'; available steps: {}",
                graph.steps.keys().cloned().collect::<Vec<_>>().join(", ")
            ))
        })?;
        roots.extend(&node.actions);
        for file in node.exports.values() {
            if let Artifact::Output { action, .. } = file {
                roots.insert(*action);
            }
        }
        for dep in &node.steps {
            step(graph, dep, visiting, roots)?;
        }
        visiting.remove(name);
        Ok(())
    }
    let name = requested.or(graph.default_step.as_deref()).ok_or_else(|| {
        Error::Config(
            "this graph has no default step; select a step or call b.default_step(...)".into(),
        )
    })?;
    let mut roots = BTreeSet::new();
    step(graph, name, &mut BTreeSet::new(), &mut roots)?;
    let mut order = Vec::new();
    let mut done = BTreeSet::new();
    for id in roots {
        action(graph, id, &mut BTreeSet::new(), &mut done, &mut order)?;
    }
    Ok(order)
}

/// Describe the selected graph without executing actions or resolving tools.
pub fn describe(graph: &BuildGraph, requested: Option<&str>) -> Result<String> {
    let mut text = String::new();
    for id in plan(graph, requested)? {
        let action = &graph.actions[id];
        let kind = match &action.recipe {
            ActionKind::Process(p) if p.cacheable => "process (cacheable)",
            ActionKind::Process(_) => "run",
            ActionKind::Rust { operation, .. } => match operation {
                quon_model::graph::RustOperation::Build => "Rust build",
                quon_model::graph::RustOperation::IntegrationTests => "Rust integration images",
                quon_model::graph::RustOperation::HostTests => "host tests and doctests",
                quon_model::graph::RustOperation::Check => "Rust check",
                quon_model::graph::RustOperation::Clippy => "Clippy",
            },
            ActionKind::Write { .. } => "write",
            ActionKind::Directory { .. } => "assemble directory",
            ActionKind::Download(_) => "pinned download",
            ActionKind::Runner { .. } => "runner",
        };
        text.push_str(&format!("{}: {kind}\n", action.name));
        for dep in action.dependencies() {
            text.push_str(&format!("  requires {}\n", graph.actions[dep].name));
        }
        if let ActionKind::Rust {
            model,
            profile,
            env,
            ..
        } = &action.recipe
        {
            text.push_str(&format!(
                "  profile {profile}; independent feature resolution\n"
            ));
            for (_, target) in model.targets.iter() {
                text.push_str(&format!(
                    "  target {}: {:?}; flags {:?}\n",
                    target.name, target.spec, target.rustc_flags
                ));
            }
            for (_, root) in model.crates.iter() {
                if let Some(package) = &root.manifest {
                    text.push_str(&format!(
                        "  package {}; features {:?}; root flags {:?}\n",
                        package.package, package.features, root.rustc_flags
                    ));
                }
            }
            for key in env.keys() {
                text.push_str(&format!("  tracked compiler environment {key}\n"));
            }
        }
    }
    Ok(text)
}

/// Execute reachable actions in parallel, once each. Rust retains its backend freshness checks.
pub fn execute(
    root: &Path,
    graph: &BuildGraph,
    requested: Option<&str>,
    options: &Options,
) -> Result<Outputs> {
    let order = plan(graph, requested)?;
    let layout = BuildLayout::new(root.join("build"), "graph");
    let _lock = CacheLock::acquire(&layout)?;
    let rustc = Arc::new(RustcInfo::load_or_probe(&layout)?);
    let mut pending: BTreeSet<_> = order.into_iter().collect();
    let mut done = BTreeSet::new();
    let mut outputs = Outputs::new();
    let jobs = options.jobs.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    });
    if jobs == 0 {
        return Err(Error::Config(
            "graph worker count must be at least one".into(),
        ));
    }
    std::thread::scope(|scope| -> Result<()> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut running = 0;
        let mut failure = None;
        while !pending.is_empty() || running > 0 {
            if failure.is_none() {
                let ready: Vec<_> = pending
                    .iter()
                    .copied()
                    .filter(|&id| graph.actions[id].dependencies().is_subset(&done))
                    .take(jobs - running)
                    .collect();
                for id in ready {
                    pending.remove(&id);
                    running += 1;
                    let inputs = outputs.clone();
                    let sender = sender.clone();
                    let rustc = rustc.clone();
                    scope.spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            execution::execute_action(root, graph, id, &inputs, options, &rustc)
                        }))
                        .unwrap_or_else(|_| {
                            Err(Error::Compile(format!(
                                "graph worker for '{}' panicked",
                                graph.actions[id].name
                            )))
                        });
                        let _ = sender.send((id, result));
                    });
                }
            }
            if running == 0 {
                break;
            }
            let (id, result) = receiver
                .recv()
                .map_err(|e| Error::Compile(format!("graph worker disconnected: {e}")))?;
            running -= 1;
            match result {
                Ok(produced) => {
                    outputs.extend(produced);
                    done.insert(id);
                }
                Err(e) => {
                    if failure.is_none() {
                        failure = Some(e);
                    }
                }
            }
        }
        // Drain running work before returning an error; dependents of a failed action
        // never start, and no process remains alive after this scoped scheduler returns.
        if let Some(error) = failure {
            return Err(error);
        }
        if !pending.is_empty() {
            return Err(Error::Config("build graph has no ready actions".into()));
        }
        Ok(())
    })?;
    for artifact in selected_exports(graph, requested)? {
        files::resolve(root, artifact, &outputs)?;
    }
    Ok(outputs)
}

fn selected_exports<'a>(
    graph: &'a BuildGraph,
    requested: Option<&str>,
) -> Result<Vec<&'a Artifact>> {
    fn collect<'a>(graph: &'a BuildGraph, name: &str, out: &mut Vec<&'a Artifact>) {
        let step = &graph.steps[name];
        out.extend(step.exports.values());
        for dependency in &step.steps {
            collect(graph, dependency, out);
        }
    }
    let name = requested
        .or(graph.default_step.as_deref())
        .ok_or_else(|| Error::Config("no step selected".into()))?;
    let mut exports = Vec::new();
    collect(graph, name, &mut exports);
    Ok(exports)
}

pub(super) fn action_directory(root: &Path, action: &quon_model::graph::Action) -> Result<PathBuf> {
    let bytes = serde_json::to_vec(action)
        .map_err(|e| Error::Config(format!("serializing action '{}': {e}", action.name)))?;
    Ok(root
        .join("build/graph/actions")
        .join(blake3::hash(&bytes).to_hex().as_str()))
}

#[cfg(test)]
mod tests;
