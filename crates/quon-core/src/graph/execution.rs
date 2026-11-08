use super::files::{copy, digest, io, output_paths, relative, replace_tree, resolve};
use super::{Options, Outputs, action_directory};
use crate::{BuildLayout, CompileCtx, DriverKind, Error, PlainReporter, Result, RustcInfo};
use quon_model::graph::{
    ActionKind, Artifact, BuildGraph, OutputKind, Process, RustOperation, Value,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub(super) fn execute_action(
    root: &Path,
    graph: &BuildGraph,
    id: usize,
    outputs: &Outputs,
    options: &Options,
    rustc: &Arc<RustcInfo>,
) -> Result<Outputs> {
    let action = &graph.actions[id];
    eprintln!("   Executing {}", action.name);
    let result = match &action.recipe {
        ActionKind::Process(process) => process_action(root, graph, id, process, outputs, options),
        ActionKind::Write { name, bytes } => {
            let paths = output_paths(root, graph, id, [(name.clone(), OutputKind::File)])?;
            let path = &paths[&(id, name.clone())];
            // Re-read the output: an edited or missing generated file must be restored.
            if !options.no_build && std::fs::read(path).ok().as_deref() != Some(bytes) {
                io(
                    path,
                    std::fs::create_dir_all(path.parent().expect("output has a parent")),
                )?;
                io(path, std::fs::write(path, bytes))?;
            }
            Ok(paths)
        }
        ActionKind::Directory { entries } => {
            let paths = output_paths(
                root,
                graph,
                id,
                [("directory".into(), OutputKind::Directory)],
            )?;
            if !options.no_build {
                let destination = &paths[&(id, "directory".into())];
                let parent = destination.parent().expect("directory output has a parent");
                io(parent, std::fs::create_dir_all(parent))?;
                let staging = io(parent, tempfile::tempdir_in(parent))?;
                for (name, source) in entries {
                    let source = resolve(root, source, outputs)?;
                    copy(&source, &staging.path().join(relative(name)?))?;
                }
                // Reassemble from the exact mapping, removing files no longer declared.
                // Compare contents before replacing so downstream Cargo sees stable inputs.
                if digest(staging.path())? != digest(destination).unwrap_or_default() {
                    replace_tree(staging, destination)?;
                }
            }
            Ok(paths)
        }
        ActionKind::Download(download) => {
            let layout = BuildLayout::new(root.join("build"), "graph");
            let path = if options.no_build {
                crate::download::download_path(&layout, download)
            } else {
                crate::download::ensure_download(&layout, download)?.0
            };
            Ok(BTreeMap::from([((id, "file".into()), path)]))
        }
        ActionKind::Rust { .. } => rust_action(root, graph, id, outputs, options, rustc),
        ActionKind::Runner {
            plugin,
            settings,
            binary,
            file_settings,
            target,
            timeout_secs,
        } => {
            let runner = options.runners.find(&action.name, plugin)?;
            let mut settings =
                serde_json::to_value(settings).map_err(|e| Error::Config(e.to_string()))?;
            for (pointer, artifact) in file_settings {
                let slot = settings.pointer_mut(pointer).ok_or_else(|| {
                    Error::Config(format!("runner setting pointer '{pointer}' does not exist"))
                })?;
                *slot = serde_json::json!(resolve(root, artifact, outputs)?);
            }
            // Runner scratch files, including writable firmware, belong to this
            // invocation. Independent launches must not share a writable image.
            let build_dir = action_directory(root, action)?.join("runner");
            io(&build_dir, std::fs::create_dir_all(&build_dir))?;
            let mut context = quon_runner::Context {
                runner: action.name.clone(),
                profile: "graph".into(),
                target: target.clone(),
                build_dir,
                settings: serde_json::from_value(settings)
                    .map_err(|e| Error::Config(e.to_string()))?,
                ..Default::default()
            };
            if let Some(mode) = options.boot_mode {
                context.overrides.insert(
                    "boot_mode".into(),
                    serde_json::to_value(mode).map_err(|e| Error::Config(e.to_string()))?,
                );
            }
            runner.validate(&context)?;
            let response = runner.prepare(&quon_runner::PrepareRequest {
                context,
                binary: resolve(root, binary, outputs)?,
                extra_args: options.extra_args.clone(),
                gdb: options.gdb,
                built: !options.no_build,
                ..Default::default()
            })?;
            for note in &response.notes {
                eprintln!("{note}");
            }
            launch(
                crate::run::runner::Invocation {
                    binary: response.program,
                    args: response.args.into_iter().map(OsString::from).collect(),
                    env: response.env,
                    timeout: options
                        .timeout_secs
                        .or(*timeout_secs)
                        .map(Duration::from_secs),
                    runner: action.name.clone(),
                    success_exit_code: response.success_exit_code,
                    notes: Vec::new(),
                },
                root,
            )?;
            Ok(Outputs::new())
        }
    };
    result.map_err(|e| Error::Compile(format!("action '{}': {e}", action.name)))
}

fn value(
    root: &Path,
    value: &Value,
    inputs: &Outputs,
    output_directory: &Path,
) -> Result<OsString> {
    match value {
        Value::Literal(text) => Ok(text.into()),
        Value::Input(file) => Ok(resolve(root, file, inputs)?.into_os_string()),
        Value::Output(name) => Ok(output_directory.join(relative(name)?).into_os_string()),
    }
}

fn process_action(
    root: &Path,
    graph: &BuildGraph,
    id: usize,
    process: &Process,
    inputs: &Outputs,
    options: &Options,
) -> Result<Outputs> {
    let paths = output_paths(root, graph, id, process.outputs.clone())?;
    if options.no_build && !process.outputs.is_empty() {
        return Ok(paths);
    }
    if process.cacheable && process.outputs.is_empty() {
        return Err(Error::Config(
            "a cacheable process must declare at least one output".into(),
        ));
    }
    let directory = action_directory(root, &graph.actions[id])?;
    io(&directory, std::fs::create_dir_all(&directory))?;
    let destination = directory.join("out");
    let stamp = directory.join("fingerprint.json");
    let program = resolve(root, &process.tool, inputs)?;
    // Freeze the inherited environment for the process and its key. It is conservative:
    // undeclared reads of inherited variables cannot silently reuse stale outputs.
    let inherited: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    let fingerprint = || -> Result<String> {
        let mut key = blake3::Hasher::new();
        key.update(b"quon.graph.process.v1\0");
        key.update(&serde_json::to_vec(process).map_err(|e| Error::Config(e.to_string()))?);
        key.update(root.as_os_str().as_encoded_bytes());
        for (name, value) in &inherited {
            hash_part(&mut key, name.as_encoded_bytes());
            hash_part(&mut key, value.as_encoded_bytes());
        }
        for input in graph.actions[id].inputs() {
            let path = resolve(root, input, inputs)?;
            hash_part(&mut key, path.as_os_str().as_encoded_bytes());
            hash_part(&mut key, digest(&path)?.as_bytes());
        }
        Ok(key.finalize().to_hex().to_string())
    };
    let input_key = fingerprint()?;
    // A hit requires matching inputs AND a digest of every current output. A failed
    // previous execution removes the record before starting, even if old files remain.
    let current_outputs = || -> Result<BTreeMap<String, String>> {
        paths
            .iter()
            .map(|((_, name), path)| Ok((name.clone(), digest(path)?)))
            .collect()
    };
    if process.cacheable
        && let Ok(bytes) = std::fs::read(&stamp)
        && let Ok(record) = serde_json::from_slice::<ProcessRecord>(&bytes)
        && record.input == input_key
        && current_outputs().ok().as_ref() == Some(&record.outputs)
    {
        if options.verbose {
            eprintln!("      Cached {}", graph.actions[id].name);
        }
        return Ok(paths);
    }
    if stamp.exists() {
        io(&stamp, std::fs::remove_file(&stamp))?;
    }
    if !process.outputs.is_empty() {
        // Processes see deterministic final paths. No dependent can run until the
        // process succeeds, and the graph lock excludes another invocation.
        if destination.exists() {
            io(&destination, std::fs::remove_dir_all(&destination))?;
        }
        io(&destination, std::fs::create_dir_all(&destination))?;
    }
    for name in process.outputs.keys() {
        let output = destination.join(relative(name)?);
        io(
            &output,
            std::fs::create_dir_all(output.parent().expect("output has parent")),
        )?;
    }
    let mut command = std::process::Command::new(&program);
    command.current_dir(root).env_clear().envs(&inherited);
    for arg in &process.args {
        command.arg(value(root, arg, inputs, &destination)?);
    }
    for (name, v) in &process.env {
        command.env(name, value(root, v, inputs, &destination)?);
    }
    if process.outputs.is_empty() {
        command.args(&options.extra_args);
    }
    let invocation = crate::run::runner::Invocation {
        binary: program.to_string_lossy().into_owned(),
        args: command.get_args().map(OsString::from).collect(),
        env: command
            .get_envs()
            .filter_map(|(k, v)| {
                v.map(|v| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.to_string_lossy().into_owned(),
                    )
                })
            })
            .collect(),
        timeout: options
            .timeout_secs
            .or(process.timeout_secs)
            .map(Duration::from_secs),
        runner: graph.actions[id].name.clone(),
        success_exit_code: Some(process.success_exit_code),
        notes: Vec::new(),
    };
    // launch handles signals and timeouts. A command's working directory is supplied
    // separately, avoiding any process-global current-directory change in graph workers.
    let result = (|| {
        let status = crate::run::launch_command(invocation, command)?;
        check_status(&graph.actions[id].name, status, process.success_exit_code)?;
        for (name, kind) in &process.outputs {
            let path = destination.join(name);
            let valid = match kind {
                OutputKind::Directory => path.is_dir(),
                OutputKind::File => path.is_file(),
                OutputKind::Executable => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        path.is_file()
                            && io(&path, std::fs::metadata(&path))?.permissions().mode() & 0o111
                                != 0
                    }
                    #[cfg(not(unix))]
                    {
                        path.is_file()
                    }
                }
            };
            if !valid {
                return Err(Error::Compile(format!(
                    "process succeeded without producing {kind:?} output '{name}'"
                )));
            }
        }
        if process.cacheable && fingerprint()? != input_key {
            return Err(Error::Compile(
                "inputs changed while the process was running; rerun this step".into(),
            ));
        }
        Ok(())
    })();
    if let Err(error) = result {
        if !process.outputs.is_empty() && destination.exists() {
            io(&destination, std::fs::remove_dir_all(&destination))?;
        }
        return Err(error);
    }
    if process.cacheable {
        let record = ProcessRecord {
            input: input_key,
            outputs: current_outputs()?,
        };
        io(
            &stamp,
            std::fs::write(
                &stamp,
                serde_json::to_vec(&record).map_err(|e| Error::Config(e.to_string()))?,
            ),
        )?;
    }
    Ok(paths)
}

fn hash_part(hash: &mut blake3::Hasher, bytes: &[u8]) {
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ProcessRecord {
    input: String,
    outputs: BTreeMap<String, String>,
}

fn rust_action(
    root: &Path,
    graph: &BuildGraph,
    id: usize,
    outputs: &Outputs,
    options: &Options,
    rustc: &Arc<RustcInfo>,
) -> Result<Outputs> {
    let ActionKind::Rust {
        model: raw,
        profile,
        operation,
        env,
    } = &graph.actions[id].recipe
    else {
        unreachable!("rust_action receives Rust recipes")
    };
    let operation = *operation;
    if !options.no_build {
        for artifact in env.values() {
            digest(&resolve(root, artifact, outputs)?)?;
        }
    }
    let (mut ctx, model, resolved) =
        prepare_rust(root, raw, profile, operation, env, outputs, rustc)?;
    ctx.verbose = options.verbose;
    ctx.color = options.color;
    ctx.lint_args.clone_from(&options.lint_args);
    run_rust(&ctx, &model, &resolved, graph, id, operation, options)
}

pub(super) fn prepare_rust(
    root: &Path,
    raw: &quon_model::RawBuildModel,
    profile: &str,
    operation: RustOperation,
    env: &BTreeMap<String, Artifact>,
    outputs: &Outputs,
    rustc: &Arc<RustcInfo>,
) -> Result<(
    CompileCtx,
    quon_model::BuildModel,
    quon_model::ResolvedConfig,
)> {
    let mut raw = raw.clone();
    for (key, artifact) in env {
        raw.env.insert(
            key.clone(),
            resolve(root, artifact, outputs)?
                .to_string_lossy()
                .into_owned(),
        );
    }
    // Build and integration-image actions for the exact same resolution share a
    // backend directory. Operation-specific check/clippy paths remain driver-scoped.
    let domain = serde_json::to_vec(&(&raw, profile)).map_err(|e| Error::Config(e.to_string()))?;
    let directory = root
        .join("build/graph/rust")
        .join(blake3::hash(&domain).to_hex().as_str());
    if !env.is_empty() {
        let mut content = blake3::Hasher::new();
        for (key, artifact) in env {
            hash_part(&mut content, key.as_bytes());
            let path = resolve(root, artifact, outputs)?;
            let value = match digest(&path) {
                Ok(value) => value,
                Err(Error::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound => {
                    "unbuilt".into()
                }
                Err(error) => return Err(error),
            };
            hash_part(&mut content, value.as_bytes());
        }
        // Cargo cannot discover arbitrary file reads performed by proc macros or
        // build scripts. Salt the compiler environment with explicit input contents,
        // even when their paths are unchanged. The backend directory stays stable.
        raw.env.insert(
            "QUON_GRAPH_INPUT_HASH".into(),
            content.finalize().to_hex().to_string(),
        );
    }
    let model = crate::script_runner::finalize(
        raw,
        root,
        &directory,
        rustc,
        &crate::config::RunSelection::All,
        &mut crate::manifest::lower::LoadedWorkspace::default(),
    )?;
    let resolved = crate::resolve_config(&model, profile, None, root, None)?;
    let driver = match operation {
        RustOperation::Check => DriverKind::Check,
        RustOperation::Clippy => DriverKind::Clippy,
        _ => DriverKind::Rustc,
    };
    let ctx = CompileCtx::new(
        BuildLayout::with_driver(directory, "graph", driver),
        rustc.clone(),
    );
    Ok((ctx, model, resolved))
}

fn run_rust(
    ctx: &CompileCtx,
    model: &quon_model::BuildModel,
    resolved: &quon_model::ResolvedConfig,
    graph: &BuildGraph,
    id: usize,
    operation: RustOperation,
    options: &Options,
) -> Result<Outputs> {
    if !options.no_build {
        let mut stdout = std::io::stdout();
        let mut stderr = std::io::stderr();
        let mut reporter = PlainReporter {
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        if matches!(
            operation,
            RustOperation::IntegrationTests | RustOperation::HostTests
        ) {
            crate::build_tests_with_reporter(ctx, model, resolved, 1, &mut reporter)?;
        } else {
            crate::build_with_reporter(ctx, model, resolved, 1, &mut reporter)?;
        }
    }
    if operation == RustOperation::HostTests {
        crate::run::host::create_tmpdir(resolved)?;
        let mut failures = Vec::new();
        for test in crate::run::host::host_tests(ctx, model, resolved)? {
            let mut args: Vec<_> = options.filter.iter().map(OsString::from).collect();
            args.extend(options.extra_args.iter().map(OsString::from));
            let mut command = test.command(&args);
            eprintln!("     Testing {} {}", test.package, test.source);
            let status = command.status().map_err(|source| Error::Io {
                path: test.program.clone(),
                source,
            })?;
            if !status.success() {
                failures.push(format!("{} {}: {status}", test.package, test.source));
            }
        }
        if !failures.is_empty() {
            return Err(Error::Compile(failures.join("\n")));
        }
    }
    let mut produced = Outputs::new();
    if matches!(operation, RustOperation::Check | RustOperation::Clippy) {
        return Ok(produced);
    }
    for (handle, path) in crate::crate_outputs(ctx, model, resolved)? {
        let def = model
            .crates
            .get(handle)
            .expect("crate_outputs returns model handles");
        let Some(cargo) = &def.cargo else { continue };
        if cargo.is_test && operation == RustOperation::IntegrationTests {
            let name = format!("test:{}:{}", cargo.package.name, cargo.rustc_name);
            produced.insert((id, name), path);
        } else if def.crate_type.is_executable() && !cargo.host_test && !cargo.is_test {
            let name = cargo.env.get("CARGO_BIN_NAME").unwrap_or(&cargo.rustc_name);
            produced.insert((id, format!("bin:{name}")), path.clone());
            produced.insert((id, format!("bin:{}", name.replace('-', "_"))), path);
        }
    }
    // Preserve Cargo target spellings at the graph boundary even when rustc's
    // crate names have normalized hyphens. Package names themselves stay intact.
    let references = graph
        .actions
        .iter()
        .flat_map(|action| action.inputs())
        .chain(graph.steps.values().flat_map(|step| step.exports.values()));
    for input in references {
        if let Artifact::Output { action, name } = input
            && *action == id
            && !produced.contains_key(&(id, name.clone()))
        {
            let normalized = match name.split(':').collect::<Vec<_>>().as_slice() {
                ["bin", target] => format!("bin:{}", target.replace('-', "_")),
                ["test", package, target] => format!("test:{package}:{}", target.replace('-', "_")),
                _ => continue,
            };
            if let Some(path) = produced.get(&(id, normalized)).cloned() {
                produced.insert((id, name.clone()), path);
            }
        }
    }
    let mut published = Outputs::new();
    for ((_, name), internal) in produced {
        let path = rust_output_path(&resolved.project_root, graph, id, &name)?;
        if !options.no_build && digest(&path).ok() != Some(digest(&internal)?) {
            copy(&internal, &path)?;
        }
        published.insert((id, name), path);
    }
    Ok(published)
}

fn rust_output_path(
    root: &Path,
    graph: &BuildGraph,
    id: usize,
    name: &str,
) -> Result<std::path::PathBuf> {
    let directory = action_directory(root, &graph.actions[id])?.join("out");
    match name.split(':').collect::<Vec<_>>().as_slice() {
        ["bin", target] => Ok(directory.join("bin").join(relative(target)?)),
        ["test", package, target] => Ok(directory
            .join("test")
            .join(relative(package)?)
            .join(relative(target)?)),
        _ => Err(Error::Config(format!(
            "invalid Rust output selector '{name}'"
        ))),
    }
}

/// Predict paths only. No generator, runner, compiler or test is executed.
pub(super) fn predict_action(root: &Path, graph: &BuildGraph, id: usize) -> Result<Outputs> {
    match &graph.actions[id].recipe {
        ActionKind::Process(process) => output_paths(root, graph, id, process.outputs.clone()),
        ActionKind::Write { name, .. } => {
            output_paths(root, graph, id, [(name.clone(), OutputKind::File)])
        }
        ActionKind::Directory { .. } => output_paths(
            root,
            graph,
            id,
            [("directory".into(), OutputKind::Directory)],
        ),
        ActionKind::Download(download) => Ok(BTreeMap::from([(
            (id, "file".into()),
            crate::download::download_path(
                &BuildLayout::new(root.join("build"), "graph"),
                download,
            ),
        )])),
        ActionKind::Runner { .. } => Ok(Outputs::new()),
        ActionKind::Rust { .. } => {
            let mut predicted = Outputs::new();
            let references = graph
                .actions
                .iter()
                .flat_map(|action| action.inputs())
                .chain(graph.steps.values().flat_map(|step| step.exports.values()));
            for artifact in references {
                if let Artifact::Output { action, name } = artifact
                    && *action == id
                {
                    predicted.insert((id, name.clone()), rust_output_path(root, graph, id, name)?);
                }
            }
            Ok(predicted)
        }
    }
}

fn check_status(name: &str, status: std::process::ExitStatus, success: i32) -> Result<()> {
    if status.code() == Some(success) {
        Ok(())
    } else {
        Err(Error::Compile(format!(
            "'{name}' exited with {status}; expected exit status {success}"
        )))
    }
}

fn launch(invocation: crate::run::runner::Invocation, root: &Path) -> Result<()> {
    let name = invocation.runner.clone();
    let success = invocation.success_exit_code.unwrap_or(0);
    let status = crate::run::launch_in(invocation, root)?;
    check_status(&name, status, success)
}
