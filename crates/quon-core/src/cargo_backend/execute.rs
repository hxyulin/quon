use crate::compile::{CompileCtx, DriverKind};
use crate::error::{Error, Result};
use crate::scheduler::NodeData;
use crate::unit::{UnitGraph, UnitId, UnitOrigin};
use cargo_metadata::{Artifact, Message};
use quon_model::{
    BuildModel, CargoBuild, CargoBuildOutput, CargoTarget, CrateType, ResolvedConfig,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn output_build(model: &BuildModel, units: &UnitGraph, unit: UnitId) -> Option<usize> {
    let UnitOrigin::Crate(h) = units.get(unit).origin else {
        return None;
    };
    model.crates.get(h)?.cargo.as_ref()?.build
}

pub(crate) fn key(build: &CargoBuild) -> Result<String> {
    let bytes = serde_json::to_vec(build)
        .map_err(|e| Error::Config(format!("serialize Cargo build {}: {e}", build.name)))?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub(super) fn target_dir(ctx: &CompileCtx, build: &CargoBuild) -> PathBuf {
    // Share Cargo's own cache across root/feature changes in one domain.
    // Different Quon targets (including equal triples with different CPUs)
    // and independently resolved host tests never share a Cargo directory.
    let domain = format!("{}\0{}\0{}", build.workspace, build.target, build.name);
    ctx.layout
        .root()
        .join("cargo")
        .join(&blake3::hash(domain.as_bytes()).to_hex()[..16])
}

pub(crate) fn command(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    build: &CargoBuild,
    subcommand: &str,
    workers: usize,
) -> Result<Command> {
    let program = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(program);
    let workspace = resolved.project_root.join(&build.workspace);
    let profile = crate::config::profile::explicit(model, &resolved.profile.name)?;
    let (base, private) = crate::config::profile::cargo_base(model, &profile, &workspace)?;
    cmd.arg(subcommand)
        .current_dir(&workspace)
        .arg("--manifest-path")
        .arg(workspace.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(target_dir(ctx, build))
        .arg("--profile")
        .arg(&private)
        .arg("--jobs")
        .arg(workers.to_string())
        .arg("--color")
        .arg(if ctx.color { "always" } else { "never" })
        .arg("--no-default-features")
        .envs(&model.env)
        .env("RUSTC", &ctx.rustc_info.rustc_path);
    if model.config_source {
        cmd.env(
            "QUON_CONFIG_RS",
            crate::generated::config_crate::source_file(ctx, resolved)?,
        );
    }
    if build.external {
        cmd.arg("--frozen").arg("--offline");
    }
    if workspace.join("Cargo.lock").is_file() {
        cmd.arg("--locked");
    }
    for root in &build.roots {
        cmd.arg("-p").arg(&root.package);
    }
    let features: Vec<_> = build
        .roots
        .iter()
        .flat_map(|r| r.features.iter().map(move |f| format!("{}/{f}", r.package)))
        .collect();
    if !features.is_empty() {
        cmd.arg("--features").arg(features.join(","));
    }
    // Explicit --target keeps target flags away from build scripts and
    // proc macros, including when the selected target is the host triple.
    let mut flags = Vec::new();
    if !model.env.is_empty() {
        // Cargo tracks env! and build-script declarations, but arbitrary
        // proc macros and scripts can read q.env too. Make changes visible
        // to Cargo's target and build-script-run fingerprints.
        let env = serde_json::to_vec(&model.env).expect("string environment serializes");
        flags.extend([
            "--cfg".into(),
            format!("quon_build_env=\"{}\"", blake3::hash(&env).to_hex()),
        ]);
    }
    let triple = if build.target == "host" {
        ctx.rustc_info.host_triple.clone()
    } else {
        let target = model
            .targets
            .get(model.targets.lookup(&build.target).expect("planned target"))
            .expect("target handle");
        if let Some(panic) = target.panic_strategy {
            flags.push(format!("-Cpanic={}", panic.as_str()));
        }
        flags.extend(target.rustc_flags.iter().cloned());
        target.spec.clone()
    };
    cmd.arg("--target").arg(&triple);
    if !flags.is_empty() {
        // Preserve Cargo's environment/config precedence. Config arrays merge;
        // when an environment source wins, append to that source instead.
        let env = |name: &str| {
            model
                .env
                .get(name)
                .map(OsString::from)
                .or_else(|| std::env::var_os(name))
        };
        if let Some(encoded) = env("CARGO_ENCODED_RUSTFLAGS") {
            let mut combined = encoded;
            if !combined.is_empty() {
                combined.push("\x1f");
            }
            combined.push(flags.join("\x1f"));
            cmd.env("CARGO_ENCODED_RUSTFLAGS", combined);
        } else if let Some(plain) = env("RUSTFLAGS") {
            let mut combined: Vec<_> = plain
                .to_string_lossy()
                .split_whitespace()
                .map(str::to_owned)
                .collect();
            combined.extend(flags);
            cmd.env("CARGO_ENCODED_RUSTFLAGS", combined.join("\x1f"));
        } else {
            cmd.arg("--config").arg(format!(
                "target.{triple}.rustflags={}",
                toml::Value::Array(flags.into_iter().map(toml::Value::String).collect())
            ));
        }
    }
    let mut settings = vec![("inherits", format!("\"{base}\""))];
    if let Some(level) = profile.opt_level {
        settings.push((
            "opt-level",
            match level {
                quon_model::OptLevel::S | quon_model::OptLevel::Z => {
                    format!("\"{}\"", level.as_str())
                }
                _ => level.as_str().into(),
            },
        ));
    }
    for (name, value) in [
        ("debug", profile.debug_info),
        ("debug-assertions", profile.debug_assertions),
        ("overflow-checks", profile.overflow_checks),
    ] {
        if let Some(value) = value {
            settings.push((name, value.to_string()));
        }
    }
    if let Some(lto) = &profile.lto {
        settings.push(("lto", format!("\"{lto}\"")));
    }
    for (name, value) in settings {
        cmd.arg("--config")
            .arg(format!("profile.{private}.{name}={value}"));
    }
    Ok(cmd)
}

pub(crate) fn execute(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    units: &UnitGraph,
    index: usize,
    workers: usize,
    stderr: &mut Vec<u8>,
) -> Result<NodeData> {
    let build = &model.cargo_builds[index];
    let external = if build.external {
        Some(crate::vendor::host::prepare(
            model,
            &ctx.layout,
            &resolved.project_root,
        )?)
    } else {
        None
    };
    let with_flags = build.outputs.iter().any(|o| !o.rustc_flags.is_empty());
    let active: std::collections::BTreeSet<_> = units
        .iter()
        .filter(|(u, _)| output_build(model, units, *u) == Some(index))
        .map(|(_, u)| u.name.as_str())
        .collect();
    let invocations: Vec<Option<&CargoBuildOutput>> = if with_flags {
        build
            .outputs
            .iter()
            .filter(|o| active.contains(o.name.as_str()))
            .map(Some)
            .collect()
    } else {
        std::iter::once(None)
            .chain(
                build
                    .outputs
                    .iter()
                    .filter(|o| {
                        !build.host_tests
                            && active.contains(o.name.as_str())
                            && matches!(o.selector, CargoTarget::Test(_))
                    })
                    .map(Some),
            )
            .collect()
    };
    let mut artifacts = Vec::new();
    let mut messages = Vec::new();
    let mut script_env = BTreeMap::new();
    for selected in invocations {
        let subcommand = if build.external {
            "build"
        } else {
            match (ctx.driver(), build.host_tests, selected.is_some()) {
                (DriverKind::Clippy, _, true) => "rustc",
                (DriverKind::Clippy, _, false) => "clippy",
                (DriverKind::Check, _, false) => "check",
                (DriverKind::Rustc, true, _) => "test",
                (_, _, true) => "rustc",
                _ => "build",
            }
        };
        let mut cmd = command(ctx, model, resolved, build, subcommand, workers)?;
        if ctx.driver() == DriverKind::Clippy && selected.is_some() {
            // cargo-clippy's trailing args also reach host build scripts.
            // Use its compiler directly under `cargo rustc`, whose final
            // target arguments stay on that target. No custom wrapper.
            cmd.env("RUSTC", ctx.driver().program(&ctx.rustc_info));
        }
        cmd.arg("--message-format=json-render-diagnostics");
        if ctx.verbose {
            cmd.arg("--verbose");
        }
        if let Some(output) = selected {
            select(&mut cmd, &output.selector);
        } else if build.host_tests {
            cmd.arg("--tests");
        }
        if build.host_tests && ctx.driver() == DriverKind::Rustc {
            cmd.arg("--no-run");
        }
        let mut extra = selected.map(|o| o.rustc_flags.clone()).unwrap_or_default();
        if ctx.driver() != DriverKind::Rustc && selected.is_some() {
            extra.push("--emit=metadata".into());
        }
        if ctx.driver() == DriverKind::Clippy && !build.external {
            extra.extend(ctx.lint_args.iter().cloned());
        }
        if !extra.is_empty() {
            cmd.arg("--").args(extra);
        }
        if ctx.verbose {
            stderr.extend_from_slice(format!("Cargo {}: {cmd:?}\n", build.name).as_bytes());
        }
        let result = cmd.output().map_err(|e| {
            Error::Compile(format!("start Cargo build {} ({cmd:?}): {e}", build.name))
        })?;
        stderr.extend_from_slice(&result.stderr);
        let mut finished = false;
        for message in Message::parse_stream(result.stdout.as_slice()) {
            match message
                .map_err(|e| Error::Compile(format!("Cargo {} message: {e}", build.name)))?
            {
                Message::CompilerArtifact(a) => {
                    messages.push(Message::CompilerArtifact(a.clone()));
                    artifacts.push(a);
                }
                Message::BuildScriptExecuted(b) => {
                    messages.push(Message::BuildScriptExecuted(b.clone()));
                    script_env.insert(b.package_id, (b.env, b.out_dir));
                }
                Message::CompilerMessage(m) => {
                    if let Some(rendered) = m.message.rendered {
                        stderr.extend_from_slice(rendered.as_bytes());
                    }
                }
                Message::BuildFinished(f) => finished = f.success,
                Message::TextLine(line) => {
                    stderr.extend_from_slice(line.as_bytes());
                    stderr.push(b'\n');
                }
                _ => {}
            }
        }
        if !result.status.success() || !finished {
            return Err(Error::Compile(format!(
                "Cargo build {} failed ({cmd:?}, status {})",
                build.name, result.status
            )));
        }
    }
    let mut published = BTreeMap::new();
    for (unit, u) in units
        .iter()
        .filter(|(u, _)| output_build(model, units, *u) == Some(index))
    {
        let output = build
            .outputs
            .iter()
            .find(|o| o.name == u.name)
            .ok_or_else(|| {
                Error::Compile(format!(
                    "Cargo {} has no declared output {}",
                    build.name, u.name
                ))
            })?;
        let artifact = artifacts
            .iter()
            .rev()
            .find(|a| matches_output(a, output))
            .ok_or_else(|| {
                Error::Compile(format!(
                    "Cargo {} did not report output {} ({})",
                    build.name, u.name, output.source
                ))
            })?;
        // A later bin/test invocation may report a library fresh after an
        // earlier invocation built it. Count work across the whole Cargo job.
        let fresh = artifacts
            .iter()
            .filter(|a| matches_output(a, output))
            .all(|a| a.fresh);
        if ctx.driver() != DriverKind::Rustc {
            published.insert(u.name.clone(), (None, fresh));
            continue;
        }
        let source = artifact_file(artifact, u.kind).ok_or_else(|| {
            Error::Compile(format!(
                "Cargo {} reported no usable artifact for {}",
                build.name, u.name
            ))
        })?;
        let paths = units.paths(unit, &ctx.layout, model, resolved)?;
        if let Some(elf) = &paths.debug_elf_path {
            publish(&source, elf)?;
            let bin = crate::compile::objcopy::probe_rust_objcopy(
                &ctx.rustc_info.rustc_path,
                &crate::compile::objcopy::rustlib_bin_dir(
                    &ctx.rustc_info.sysroot,
                    &ctx.rustc_info.host_triple,
                ),
            )?;
            crate::compile::objcopy::run_objcopy_to_binary(&bin, elf, &paths.output_path)?;
        } else {
            publish(&source, &paths.output_path)?;
        }
        if build.host_tests {
            let mut env = runtime_env(ctx, model, resolved, build)?;
            if let Some((vars, dir)) = script_env.get(&artifact.package_id) {
                env.extend(
                    vars.iter()
                        .map(|(k, v)| (OsString::from(k), OsString::from(v))),
                );
                env.insert("OUT_DIR".into(), dir.as_str().into());
            }
            let bytes = serde_json::to_vec(&env.into_iter().collect::<Vec<_>>())
                .map_err(|e| Error::Compile(format!("serialize Cargo test environment: {e}")))?;
            crate::files::write_atomic(
                &env_file(&paths.output_path),
                &bytes,
                crate::files::Durability::Cache,
            )?;
        }
        published.insert(u.name.clone(), (Some(paths.output_path), fresh));
    }
    let mut library_inputs = crate::compile::extern_map::CargoLibraries::default();
    if let Some(metadata) = external {
        let libraries: Vec<_> = artifacts
            .iter()
            .cloned()
            .filter_map(crate::cargo::library)
            .collect();
        library_inputs.search_dirs = crate::cargo::search_dirs(&libraries).into_iter().collect();
        library_inputs.inputs = libraries
            .iter()
            .flat_map(|lib| std::iter::once(lib.linkable.clone()).chain(lib.metadata.clone()))
            .collect();
        // A native library can change while its Rust wrapper stays byte-identical.
        // Include the files from Cargo's build-script link-search directories.
        for message in &messages {
            if let Message::BuildScriptExecuted(script) = message {
                for linked in &script.linked_paths {
                    if !library_inputs
                        .link_search
                        .iter()
                        .any(|p| p == linked.as_str())
                    {
                        library_inputs.link_search.push(linked.to_string());
                    }
                    let dir = PathBuf::from(
                        linked
                            .as_str()
                            .split_once('=')
                            .map_or(linked.as_str(), |(_, path)| path),
                    );
                    if dir.is_dir() {
                        library_inputs.search_dirs.push(dir.clone());
                        for entry in std::fs::read_dir(&dir).map_err(|source| Error::Io {
                            path: dir.clone(),
                            source,
                        })? {
                            let path = entry
                                .map_err(|source| Error::Io {
                                    path: dir.clone(),
                                    source,
                                })?
                                .path();
                            if path.is_file() {
                                library_inputs.inputs.push(path);
                            }
                        }
                    }
                }
            }
        }
        library_inputs.inputs.sort();
        library_inputs.inputs.dedup();
        library_inputs.search_dirs.sort();
        library_inputs.search_dirs.dedup();
        let resolve = metadata.resolve.as_ref().ok_or_else(|| {
            Error::Compile("host dependencies: Cargo returned no resolved graph".into())
        })?;
        let root = metadata.root_package().ok_or_else(|| {
            Error::Compile("host dependencies: Cargo returned no root package".into())
        })?;
        let node = resolve
            .nodes
            .iter()
            .find(|n| n.id == root.id)
            .ok_or_else(|| {
                Error::Compile("host dependency root is absent from Cargo's graph".into())
            })?;
        let target = target_dir(ctx, build).join(&ctx.rustc_info.host_triple);
        for (_, dep) in model
            .external_deps
            .iter()
            .filter(|(_, d)| d.target == quon_model::TargetSpec::Host)
        {
            let id = node
                .deps
                .iter()
                .find(|edge| {
                    metadata.packages.iter().any(|p| {
                        p.id == edge.pkg && p.name.replace('-', "_") == dep.name.replace('-', "_")
                    })
                })
                .map(|edge| &edge.pkg)
                .ok_or_else(|| {
                    Error::Compile(format!(
                        "host dependency {} is absent from Cargo's graph",
                        dep.name
                    ))
                })?;
            let library = libraries
                .iter()
                .find(|lib| {
                    &lib.artifact.package_id == id
                        && (lib.artifact.target.is_proc_macro()
                            || lib.linkable.starts_with(&target))
                })
                .ok_or_else(|| {
                    Error::Compile(format!(
                        "Cargo reported no library for host dependency {} ({id})",
                        dep.name
                    ))
                })?;
            published.insert(
                dep.name.replace('-', "_"),
                (Some(library.linkable.clone()), library.artifact.fresh),
            );
        }
    }
    let bytes = serde_json::to_vec(&messages)
        .map_err(|e| Error::Compile(format!("serialize Cargo outputs: {e}")))?;
    crate::files::write_atomic(
        &target_dir(ctx, build).join("last-build.json"),
        &bytes,
        crate::files::Durability::Cache,
    )?;
    let mut identities: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    let triple = if build.target == "host" {
        ctx.rustc_info.host_triple.as_str()
    } else {
        &model
            .targets
            .get(model.targets.lookup(&build.target).expect("planned target"))
            .expect("target handle")
            .spec
    };
    let target = target_dir(ctx, build).join(triple);
    for artifact in &artifacts {
        if artifact.target.is_custom_build() {
            continue;
        }
        let platform = if build.target != "host"
            && artifact
                .filenames
                .iter()
                .any(|p| p.as_std_path().starts_with(&target))
        {
            &build.target
        } else {
            "host"
        };
        let key = format!(
            "{}\0{}\0{:?}\0{}",
            artifact.package_id, artifact.target.name, artifact.target.kind, platform
        );
        let files = artifact
            .filenames
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("\0");
        identities.entry(key).or_default().insert(files);
    }
    Ok(NodeData::Cargo {
        outputs: published,
        libraries: library_inputs,
        identities,
    })
}

fn select(cmd: &mut Command, target: &CargoTarget) {
    match target {
        CargoTarget::Lib | CargoTarget::LibTest => {
            cmd.arg("--lib");
        }
        CargoTarget::Bin(name) | CargoTarget::BinTest(name) => {
            cmd.arg("--bin").arg(name);
        }
        CargoTarget::Test(name) => {
            cmd.arg("--test").arg(name);
        }
    }
}

fn matches_output(artifact: &Artifact, output: &CargoBuildOutput) -> bool {
    let test = matches!(
        output.selector,
        CargoTarget::LibTest | CargoTarget::BinTest(_) | CargoTarget::Test(_)
    );
    artifact.package_id.repr == output.package_id
        && artifact.target.src_path.as_str() == output.source
        && artifact.profile.test == test
        && match &output.selector {
            CargoTarget::Lib | CargoTarget::LibTest => {
                artifact.target.is_lib()
                    || artifact.target.is_rlib()
                    || artifact.target.is_staticlib()
                    || artifact.target.is_proc_macro()
            }
            CargoTarget::Bin(name) | CargoTarget::BinTest(name) => {
                artifact.target.is_bin() && artifact.target.name == *name
            }
            CargoTarget::Test(name) => artifact.target.is_test() && artifact.target.name == *name,
        }
}

fn artifact_file(artifact: &Artifact, kind: CrateType) -> Option<PathBuf> {
    if matches!(
        kind,
        CrateType::Bin | CrateType::RawBinary | CrateType::Test
    ) {
        return artifact.executable.clone().map(|p| p.into_std_path_buf());
    }
    let extensions: &[&str] = match kind {
        CrateType::ProcMacro => &["dylib", "so", "dll"],
        CrateType::StaticLib => &["a", "lib"],
        _ => &["rlib"],
    };
    artifact
        .filenames
        .iter()
        .find(|p| p.extension().is_some_and(|e| extensions.contains(&e)))
        .map(|p| p.clone().into_std_path_buf())
}

fn publish(source: &Path, dest: &Path) -> Result<()> {
    // Cargo checked freshness. Compare the destination too: a removed or edited
    // published copy must never be treated as a Cargo cache hit and served.
    let bytes = std::fs::read(source).map_err(|e| Error::Io {
        path: source.into(),
        source: e,
    })?;
    let permissions = std::fs::metadata(source)
        .map_err(|e| Error::Io {
            path: source.into(),
            source: e,
        })?
        .permissions();
    if std::fs::read(dest).ok().as_deref() == Some(&bytes)
        && std::fs::metadata(dest).is_ok_and(|m| m.permissions() == permissions)
    {
        return Ok(());
    }
    let parent = dest.parent().expect("output parent");
    std::fs::create_dir_all(parent).map_err(|e| Error::Io {
        path: parent.into(),
        source: e,
    })?;
    let temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| Error::Io {
        path: parent.into(),
        source: e,
    })?;
    std::fs::copy(source, temp.path()).map_err(|e| Error::Io {
        path: source.into(),
        source: e,
    })?;
    temp.persist(dest).map_err(|e| Error::Io {
        path: dest.into(),
        source: e.error,
    })?;
    Ok(())
}

fn env_file(binary: &Path) -> PathBuf {
    let mut path = binary.as_os_str().to_os_string();
    path.push(".cargo-env.json");
    path.into()
}

pub(crate) fn test_env(binary: &Path) -> Result<Vec<(OsString, OsString)>> {
    let file = env_file(binary);
    match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| Error::Config(format!("Cargo test environment {}: {e}", file.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(Error::Io {
            path: file,
            source: e,
        }),
    }
}

fn runtime_env(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    build: &CargoBuild,
) -> Result<BTreeMap<OsString, OsString>> {
    let loader = if cfg!(target_os = "macos") {
        "DYLD_FALLBACK_LIBRARY_PATH"
    } else if cfg!(windows) {
        "PATH"
    } else {
        "LD_LIBRARY_PATH"
    };
    let target = target_dir(ctx, build);
    let profile = crate::config::profile::explicit(model, &resolved.profile.name)?;
    let (_, private) = crate::config::profile::cargo_base(
        model,
        &profile,
        &resolved.project_root.join(&build.workspace),
    )?;
    let mut dirs = vec![
        target
            .join(&ctx.rustc_info.host_triple)
            .join(&private)
            .join("deps"),
        target.join(&private).join("deps"),
        ctx.rustc_info
            .sysroot
            .join("lib/rustlib")
            .join(&ctx.rustc_info.host_triple)
            .join("lib"),
    ];
    if let Some(existing) = std::env::var_os(loader) {
        dirs.extend(std::env::split_paths(&existing));
    }
    let value = std::env::join_paths(dirs)
        .map_err(|e| Error::Config(format!("Cargo test library paths: {e}")))?;
    let tmp = target.join("tmp");
    std::fs::create_dir_all(&tmp).map_err(|e| Error::Io {
        path: tmp.clone(),
        source: e,
    })?;
    Ok([
        (loader.into(), value),
        ("CARGO_TARGET_TMPDIR".into(), tmp.into_os_string()),
    ]
    .into_iter()
    .collect())
}

pub(crate) fn doctest_command(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    index: usize,
) -> Result<Command> {
    let build = &model.cargo_builds[index];
    let mut cmd = command(ctx, model, resolved, build, "test", 1)?;
    // Keep the selected roots together: selecting one package here would
    // discard feature requests from the others and change its doctests.
    cmd.arg("--doc").arg("--no-fail-fast");
    Ok(cmd)
}
