//! Quon core library.
//!
//! Host-side build-system primitives consumed by the `quon` binary
//! and external embedders. The top-level entry points
//! ([`resolve_config`], [`build`], [`clean`], [`configure`],
//! [`find_project_root`]) are the stable surface that CLI and editor
//! integrations should depend on; everything inside `pub mod` blocks is
//! considered semi-internal and may be reshaped between MVP releases.

pub mod analyzer;
pub mod build_script;
pub mod cache;
mod cargo;
mod cargo_backend;
pub mod compile;
pub mod config;
pub mod copies;
pub mod download;
pub mod error;
mod files;
pub mod fmt;
pub mod generated;
pub mod graph;
pub mod home;
pub mod image;
pub mod kconfig;
pub mod manifest;
pub mod project_root;
pub mod rule;
pub mod run;
pub mod scheduler;
pub mod script_runner;
pub mod sysroot;
/// Helpers for Quon's own tests; not a stable API.
#[doc(hidden)]
pub mod testing;
pub mod unit;
pub mod vendor;

pub use cache::{CacheLock, FingerprintStore, Freshness, FreshnessQuery, StaleReason};
pub use compile::{
    ArtifactMap, BuildLayout, CompileCtx, CompileUnitInput, DriverKind, Emit, RustcCommandBuilder,
    RustcInfo, compile_unit,
};
pub use error::{Diagnostic, Error, Level, Result};
pub use project_root::find_project_root;
pub use rule::builtin::ExecRule;
pub use rule::{RuleCtx, RuleFn, RuleRegistry};
pub use run::{Prepared, RunOptions, TestOptions, TestStatus};
pub use scheduler::{
    BuildSummary, Dag, DagNode, JobDispatcher, JobInfo, JobKind, JobOutcome, NodeId, PlainReporter,
    Reporter, WorkerPool, build_dag, execute_pipeline,
};
pub use sysroot::ensure_sysroot;

// Re-export the model crate for convenience — embedders can use either
// `quon_core::model::BuildModel` or `quon_model::BuildModel`.
pub use quon_model as model;

use quon_model::{BuildModel, ConfigValue, ResolvedConfig};
use std::collections::BTreeMap;
use std::path::Path;

/// Load a [`BuildModel`] from `<project_root>/quon.rs`.
///
/// This is the canonical entry point. CLI subcommands and embedders
/// should call this rather than `script_runner::compile_and_run` directly.
///
/// With several `q.run(..)` entries, every entry's package stays and no
/// profile has a run binary ([`config::RunSelection::All`]); use
/// [`load_build_model_for`] to build one entry.
pub fn load_build_model(project_root: &Path) -> Result<BuildModel> {
    load_build_model_for(project_root, &config::RunSelection::All)
}

/// [`load_build_model`] for the run entry `selection` picks. Features
/// resolve over that entry's packages alone; see
/// [`config::select_run`].
pub fn load_build_model_for(
    project_root: &Path,
    selection: &config::RunSelection,
) -> Result<BuildModel> {
    let rs_path = project_root.join("quon.rs");
    if rs_path.is_file() {
        let layout = compile::BuildLayout::new(project_root.join("build"), "script-runner");
        let info = compile::RustcInfo::load_or_probe(&layout)?;
        return script_runner::compile_and_run(project_root, layout.root(), &info, selection);
    }
    Err(Error::Config(format!(
        "no quon.rs in {}",
        project_root.display()
    )))
}

/// [`load_build_model_for`] for several run entries, with `quon.rs` run
/// and the workspace manifests read once. Models come back in
/// `selections` order.
pub fn load_build_models_for(
    project_root: &Path,
    selections: &[config::RunSelection],
) -> Result<Vec<BuildModel>> {
    let rs_path = project_root.join("quon.rs");
    if !rs_path.is_file() {
        return Err(Error::Config(format!(
            "no quon.rs in {}",
            project_root.display()
        )));
    }
    let layout = compile::BuildLayout::new(project_root.join("build"), "script-runner");
    let info = compile::RustcInfo::load_or_probe(&layout)?;
    script_runner::compile_and_run_entries(project_root, layout.root(), &info, selections)
}

/// The model `<project_root>/quon.rs` prints, before `.kconfig`
/// includes are merged and Cargo workspace packages are expanded. For
/// commands that must work while the full load would fail, such as
/// `quon vendor` refilling a stale vendor directory.
pub fn load_raw_build_model(project_root: &Path) -> Result<quon_model::RawBuildModel> {
    let layout = compile::BuildLayout::new(project_root.join("build"), "script-runner");
    let info = compile::RustcInfo::load_or_probe(&layout)?;
    script_runner::compile_and_run_raw(project_root, layout.root(), &info)
}

/// The names of the `q.run(..)` entries in `<project_root>/quon.rs`, in
/// declaration order. A project's single entry may have no name, and
/// then the list is empty.
pub fn run_entry_names(project_root: &Path) -> Result<Vec<String>> {
    Ok(config::run_entry_names(&load_raw_build_model(
        project_root,
    )?))
}

/// Resolve a [`BuildModel`] into a [`ResolvedConfig`] for a specific
/// profile, optionally overriding the target and per-option config
/// values.
///
/// Thin wrapper around [`config::resolve`]. The `target` argument overrides the profile's declared
/// target when `Some`; pass `None` to use whatever target the profile
/// itself selected. `overrides` is typically loaded from a per-developer
/// `.quon-config` file.
pub fn resolve_config(
    model: &BuildModel,
    profile: &str,
    target: Option<&str>,
    project_root: &Path,
    overrides: Option<&BTreeMap<String, ConfigValue>>,
) -> Result<ResolvedConfig> {
    config::resolve(model, profile, target, project_root, overrides)
}

/// Top-level build entry point. Builds the DAG, runs the scheduler, and
/// returns a
/// [`BuildSummary`] describing how many cacheable steps actually ran
/// rustc versus how many were short-circuited by the cache.
///
/// Uses the default set of built-in rules (`RuleRegistry::with_builtins`)
/// and the host's parallelism from `std::thread::available_parallelism`
/// (fallback 1). Callers that need to pin the worker count (CI
/// reproducibility, scheduler debugging, `-j` from the CLI) should use
/// [`build_with_workers`] instead.
pub fn build(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
) -> Result<BuildSummary> {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    build_with_workers(ctx, model, resolved, workers)
}

/// Like [`build`], but pins the worker count instead of probing the host.
///
/// `workers` must be ≥ 1. The CLI's `-j/--jobs` flag is validated at
/// parse time so this assertion only fires on programmatic misuse.
///
/// Use this when:
/// - the CLI user passed `-j N` and expects exactly N workers,
/// - a CI run needs deterministic interleaving (e.g. `-j 1` for stable
///   stdout in golden tests),
/// - you're debugging a scheduler issue and want to bisect parallelism.
///
/// Integration tests are not built; see [`build_tests_with_reporter`].
pub fn build_with_workers(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    workers: usize,
) -> Result<BuildSummary> {
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    build_with_reporter(
        ctx,
        model,
        resolved,
        workers,
        &mut PlainReporter {
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
    )
}

/// Like [`build_with_workers`], but sends job events and job output to
/// `reporter` instead of writing them to the process's stdout and
/// stderr. The CLI uses this to draw status lines.
///
/// A normal build leaves out the integration tests and what only they
/// link. Check and clippy
/// keep them, as `cargo clippy --all-targets` does, so test code is
/// linted.
pub fn build_with_reporter(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    workers: usize,
    reporter: &mut dyn Reporter,
) -> Result<BuildSummary> {
    if ctx.driver() == DriverKind::Rustc {
        execute(
            ctx,
            model,
            &without_tests(model, resolved),
            workers,
            reporter,
        )
    } else {
        execute(ctx, model, resolved, workers, reporter)
    }
}

/// Like [`build_with_reporter`], for several run entries of one
/// project, each with its own model and resolved config, in one
/// schedule. Nodes that two entries share run once. The summary counts
/// each shared node once. See `scheduler::merged`.
pub fn build_entries_with_reporter(
    ctx: &CompileCtx,
    entries: &[(&BuildModel, &ResolvedConfig)],
    workers: usize,
    reporter: &mut dyn Reporter,
) -> Result<BuildSummary> {
    assert!(
        workers >= 1,
        "build_entries_with_reporter requires workers >= 1"
    );
    let resolved: Vec<ResolvedConfig> = entries
        .iter()
        .map(|&(model, resolved)| {
            if ctx.driver() == DriverKind::Rustc {
                without_tests(model, resolved)
            } else {
                resolved.clone()
            }
        })
        .collect();
    // One lock for the whole schedule: the entries share the build
    // directory, and a second acquire from this process would wait on
    // the first.
    let _cache_guard = CacheLock::acquire(&ctx.layout)?;
    let rules = rule::RuleRegistry::with_builtins();
    note_legacy_cache_removal(ctx, reporter)?;
    let vendor_ctxs = entries
        .iter()
        .zip(&resolved)
        .map(|(&(model, _), resolved)| {
            crate::vendor::cross::build_cross_vendor_context(
                model,
                &ctx.layout,
                &ctx.rustc_info,
                &resolved.project_root,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let pipelines: Vec<scheduler::EntryPipeline<'_>> = entries
        .iter()
        .zip(&resolved)
        .zip(&vendor_ctxs)
        .map(
            |((&(model, _), resolved), vendor_ctx)| scheduler::EntryPipeline {
                model,
                resolved,
                vendor_ctx,
            },
        )
        .collect();
    scheduler::execute_entries(ctx, &pipelines, &rules, workers, reporter)
}

/// The crates that building `entries` together would compile more than
/// once, and why; see [`copies`]. Lowers each entry as
/// [`build_entries_with_reporter`] would, and compiles nothing.
pub fn find_copies(
    ctx: &CompileCtx,
    entries: &[(&str, &BuildModel, &ResolvedConfig)],
) -> Result<Vec<copies::CopyGroup>> {
    let analysis = entries
        .iter()
        .map(|&(_, model, resolved)| cargo_backend::analysis_model(ctx, model, resolved))
        .collect::<Result<Vec<_>>>()?;
    let entries: Vec<_> = entries
        .iter()
        .zip(&analysis)
        .map(|(&(name, model, resolved), analysis)| {
            let (model, resolved) = analysis
                .as_ref()
                .map(|(m, r)| (m, r))
                .unwrap_or((model, resolved));
            (name, model, resolved)
        })
        .collect();
    let lowered = entries
        .iter()
        .map(|&(_, model, resolved)| {
            let resolved = without_tests(model, resolved);
            let vendor_ctx = crate::vendor::cross::build_cross_vendor_context(
                model,
                &ctx.layout,
                &ctx.rustc_info,
                &resolved.project_root,
            )?;
            unit::lower(model, &resolved, &vendor_ctx)
        })
        .collect::<Result<Vec<_>>>()?;
    let units: Vec<copies::EntryUnits<'_>> = entries
        .iter()
        .zip(&lowered)
        .map(|(&(name, model, _), units)| copies::EntryUnits { name, model, units })
        .collect();
    Ok(copies::find(&units))
}

/// Like [`build_with_reporter`], but also builds the integration
/// tests, for `quon test`.
pub fn build_tests_with_reporter(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    workers: usize,
    reporter: &mut dyn Reporter,
) -> Result<BuildSummary> {
    execute(ctx, model, resolved, workers, reporter)
}

/// `resolved` without the test-only crates: the integration tests and
/// what only they link. No other crate depends on those (the build's
/// own resolve never reaches them), so dropping them leaves every other
/// crate's inputs intact.
fn without_tests(model: &BuildModel, resolved: &ResolvedConfig) -> ResolvedConfig {
    let mut resolved = resolved.clone();
    resolved
        .crates
        .retain(|c| !model.crates.get(c.handle).is_some_and(|k| k.is_test_only()));
    resolved
}

/// The primary output of each crate in `resolved`, from the unit
/// lowering a build of `resolved` runs, so the paths are the files that
/// build writes. Builds nothing.
pub fn crate_outputs(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
) -> Result<BTreeMap<quon_model::Handle<quon_model::CrateDef>, std::path::PathBuf>> {
    let vendor_ctx = crate::vendor::cross::build_cross_vendor_context(
        model,
        &ctx.layout,
        &ctx.rustc_info,
        &resolved.project_root,
    )?;
    let units = unit::lower(model, resolved, &vendor_ctx)?;
    let mut out = BTreeMap::new();
    for (&h, &id) in units.unit_of_crate() {
        out.insert(
            h,
            units.paths(id, &ctx.layout, model, resolved)?.output_path,
        );
    }
    Ok(out)
}

/// Run the pipeline over every crate in `resolved`.
fn execute(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    workers: usize,
    reporter: &mut dyn Reporter,
) -> Result<BuildSummary> {
    assert!(workers >= 1, "build_with_workers requires workers >= 1");

    // Cross-process lock around the build directory. Held for the
    // entire build so concurrent `quon build` invocations in the same
    // project serialise instead of clobbering each other's outputs and
    // records. Bound to a name so it lives until the end of the
    // function. See `cache::lock` for the rationale.
    let _cache_guard = CacheLock::acquire(&ctx.layout)?;

    let rules = rule::RuleRegistry::with_builtins();
    note_legacy_cache_removal(ctx, reporter)?;
    // Build the cross-target vendor context by reading per-target
    // scratch workspaces populated by `quon vendor`. For host-only
    // models this short-circuits to an empty context with no cargo
    // invocation, so projects without cross deps pay zero overhead.
    // Models declaring cross deps without populated workspaces
    // produce a "run `quon vendor`" diagnostic.
    let vendor_ctx = crate::vendor::cross::build_cross_vendor_context(
        model,
        &ctx.layout,
        &ctx.rustc_info,
        &resolved.project_root,
    )?;
    // Each node writes its own record when it finishes, so a failed
    // build keeps the records of every node that did finish.
    scheduler::execute_pipeline(ctx, model, resolved, &vendor_ctx, &rules, workers, reporter)
}

/// Remove an older Quon's cache, and say so.
fn note_legacy_cache_removal(ctx: &CompileCtx, reporter: &mut dyn Reporter) -> Result<()> {
    if cache::remove_legacy_cache(&ctx.layout)? {
        reporter.note(&format!(
            "removed the build cache of an older Quon ({}) and its outputs; \
             this build starts clean",
            ctx.layout.legacy_cache_manifest().display()
        ));
    }
    Ok(())
}

/// Run the compile pipeline as a `quon check` (metadata-only) pass.
///
/// Equivalent to [`build_with_workers`] except the caller is required
/// to construct `ctx` with a [`BuildLayout`] whose driver is
/// [`DriverKind::Check`]. The layout drives:
///
/// - the `--emit=metadata,dep-info` override on every per-crate rustc
///   invocation (suppressing codegen and link),
/// - the `tool/check/` subdirectory namespace for output, so the run
///   does not clobber a parallel `quon build` cache.
///
/// The sysroot, generated config crate, and fingerprint records are
/// deliberately shared with `quon build` — running check after build
/// (or vice versa) hits a hot sysroot cache and never invalidates the
/// other tool's freshness records.
pub fn check_with_workers(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    workers: usize,
) -> Result<BuildSummary> {
    debug_assert_eq!(
        ctx.driver(),
        DriverKind::Check,
        "check_with_workers requires a CompileCtx whose layout was constructed with DriverKind::Check"
    );
    build_with_workers(ctx, model, resolved, workers)
}

/// Run the compile pipeline as a `quon clippy` (clippy-driver +
/// metadata-only) pass.
///
/// Same contract as [`check_with_workers`], except the layout's driver
/// must be [`DriverKind::Clippy`]. That selects `clippy-driver` as the
/// program path (resolved via `$CLIPPY_DRIVER` → sibling-of-rustc →
/// PATH), keeps the metadata-only emit, and routes user-crate output
/// under `tool/clippy/` so clippy artifacts never collide with build
/// or check artifacts.
pub fn clippy_with_workers(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    workers: usize,
) -> Result<BuildSummary> {
    debug_assert_eq!(
        ctx.driver(),
        DriverKind::Clippy,
        "clippy_with_workers requires a CompileCtx whose layout was constructed with DriverKind::Clippy"
    );
    build_with_workers(ctx, model, resolved, workers)
}

/// Remove the quon build directory.
///
/// When `keep_sysroot` is `false`, the entire `layout.root()` is
/// removed.
///
/// When `true`, every entry under `layout.root()` is removed except the
/// `sysroot/` directory, the lockfile, and the sysroot records in
/// `.fingerprint/` (the node's `sysroot:<target>` record and the
/// per-crate `sysroot:<target>:<crate>` records, whose files start with
/// `sysroot_`). The next build then finds the sysroot fresh instead of
/// rebuilding it.
///
/// `NotFound` errors on the root are treated as success — "clean"
/// of an already-clean tree is a no-op.
pub fn clean(layout: &BuildLayout, keep_sysroot: bool) -> Result<()> {
    let root = layout.root();
    if !root.exists() {
        return Ok(());
    }

    // Hold the same lock that `build` takes, for the same reason: a
    // clean racing an in-flight build could `rm -rf` files the builder
    // is in the middle of writing. Acquire after the existence check so
    // we don't create a build dir on a no-op clean.
    let _cache_guard = CacheLock::acquire(layout)?;

    if !keep_sysroot {
        return cache::remove_path(root);
    }
    let fingerprints = layout.fingerprint_dir();
    for path in dir_entries(root)? {
        let name = path.file_name().unwrap_or_default();
        if name == "sysroot" || name == ".lock" {
            continue;
        }
        if path == fingerprints {
            for record in dir_entries(&fingerprints)? {
                let keep = record
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("sysroot_"));
                if !keep {
                    cache::remove_path(&record)?;
                }
            }
            continue;
        }
        cache::remove_path(&path)?;
    }
    Ok(())
}

/// Entries of `dir`, sorted.
fn dir_entries(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    let io = |e| Error::Io {
        path: dir.to_path_buf(),
        source: e,
    };
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io)? {
        out.push(entry.map_err(io)?.path());
    }
    out.sort();
    Ok(out)
}

/// Generate a `rust-project.json` file for rust-analyzer at `output`
/// (defaulting to `<project_root>/rust-project.json`) and ensure the
/// generated config crate has at least a stub `lib.rs` so rust-analyzer
/// does not see a dangling root.
///
/// The stub is only written if the file does not already exist; the
/// real generated content is written by [`build`] on the next run and
/// will overwrite the stub idempotently.
///
/// When `<project_root>/quon.rs` exists, the emitted JSON also includes
/// a lib crate entry for it, depending on the quon-config sources that
/// the shared library in `$QUON_HOME` was built from, so rust-analyzer
/// resolves its types. Loading the model has already built that
/// library, so this reads its manifest. If it cannot be found, the
/// quon.rs entry is omitted and the user gets a degraded but
/// functional rust-analyzer view of the kernel sources.
pub fn configure(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
    output: Option<&Path>,
) -> Result<()> {
    let cargo_model = model;
    let analysis = cargo_backend::analysis_model(ctx, model, resolved)?;
    let (model, resolved) = analysis
        .as_ref()
        .map(|(m, r)| (m, r))
        .unwrap_or((model, resolved));
    let quon_rs_path = resolved.project_root.join("quon.rs");
    let (opt_rs, opt_lib_rs) = if quon_rs_path.is_file() {
        match script_runner::ensure_config_lib(&ctx.rustc_info) {
            Ok(lib) if lib.paths.quon_config_src.is_some() => {
                (Some(quon_rs_path), lib.paths.quon_config_src)
            }
            _ => (None, None),
        }
    } else {
        (None, None)
    };

    // Lower with the vendor context the build uses, so `Dependency`
    // crates get entries and their dependents' paths match the build.
    // Before `quon vendor` has run there is no context; the file then
    // leaves those crates out instead of failing.
    let vendor_ctx = crate::vendor::cross::build_cross_vendor_context(
        model,
        &ctx.layout,
        &ctx.rustc_info,
        &resolved.project_root,
    )
    .unwrap_or_default();
    let units = unit::lower(model, resolved, &vendor_ctx)?;
    let script_outputs =
        analyzer::read_script_outputs(&units, &ctx.store, &ctx.layout, model, resolved);
    let mut json = analyzer::generate_rust_project_json_with_script(
        &analyzer::AnalyzerInput {
            model,
            resolved,
            layout: &ctx.layout,
            rustc_info: &ctx.rustc_info,
            units: &units,
            vendor_ctx: &vendor_ctx,
            script_outputs: &script_outputs,
        },
        opt_rs.as_deref(),
        opt_lib_rs.as_deref(),
    );

    if model.config_source {
        let path = generated::config_crate::source_file(ctx, resolved)?;
        for entry in json["crates"].as_array_mut().into_iter().flatten() {
            if let Some(env) = entry["env"].as_object_mut() {
                env.insert(
                    "QUON_CONFIG_RS".into(),
                    serde_json::Value::String(path.to_string_lossy().into_owned()),
                );
            }
            if let Some(dirs) = entry["source"]["include_dirs"].as_array_mut() {
                dirs.push(serde_json::Value::String(
                    path.parent()
                        .expect("generated source parent")
                        .to_string_lossy()
                        .into_owned(),
                ));
            }
        }
    }
    cargo_backend::annotate_analysis(ctx, cargo_model, &mut json)?;
    let default_path;
    let output_path = match output {
        Some(p) => p,
        None => {
            default_path = resolved.project_root.join("rust-project.json");
            &default_path
        }
    };
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let file = std::fs::File::create(output_path).map_err(|e| Error::Io {
        path: output_path.to_path_buf(),
        source: e,
    })?;
    serde_json::to_writer_pretty(file, &json).map_err(|e| Error::Io {
        path: output_path.to_path_buf(),
        source: std::io::Error::other(e),
    })?;

    // --- Materialise the config-crate stub ---
    //
    // rust-analyzer refuses to index a workspace with a dangling
    // `root_module`. The analyzer always points the generated config
    // crate at `<layout.generated_config_crate_dir()>/src/lib.rs`, so
    // we make sure that path exists with at least a comment header.
    // `quon build` will overwrite it with the real generated source
    // on the next run, so this is idempotent.
    let stub_dir = ctx.layout.generated_config_crate_dir().join("src");
    let stub_path = stub_dir.join("lib.rs");
    if !stub_path.exists() {
        std::fs::create_dir_all(&stub_dir).map_err(|e| Error::Io {
            path: stub_dir.clone(),
            source: e,
        })?;
        let stub = "// Generated config crate stub. Populated by `quon build`.\n\
                    #![no_std]\n\
                    #![allow(dead_code)]\n";
        std::fs::write(&stub_path, stub.as_bytes()).map_err(|e| Error::Io {
            path: stub_path.clone(),
            source: e,
        })?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use quon_model::{BuildModel, PanicStrategy, ProjectDef, ResolvedProfile, TargetDef};
    use std::fs;
    use std::sync::Arc;

    fn fake_rustc_info() -> RustcInfo {
        RustcInfo {
            rustc_path: std::path::PathBuf::from("/usr/bin/rustc"),
            rustc_arg: "rustc".into(),
            version: "rustc 0.0.0".into(),
            host_triple: "x86_64-unknown-linux-gnu".into(),
            commit_hash: None,
            release: "0.0.0".into(),
            sysroot: std::path::PathBuf::from("/fake-sysroot"),
            rust_src: None,
            mtime_ns: 0,
        }
    }

    fn make_ctx(build_root: &Path) -> CompileCtx {
        let layout = BuildLayout::new(build_root, "demo");
        fs::create_dir_all(build_root).unwrap();
        CompileCtx::new(layout, Arc::new(fake_rustc_info()))
    }

    #[test]
    fn clean_removes_entire_root_when_not_keep_sysroot() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("build");
        fs::create_dir_all(build.join("sysroot")).unwrap();
        fs::create_dir_all(build.join("cross")).unwrap();
        fs::write(build.join("cache-manifest.json"), b"{}").unwrap();
        let layout = BuildLayout::new(&build, "demo");

        clean(&layout, false).expect("clean ok");
        assert!(!build.exists(), "build dir must be gone");
    }

    #[test]
    fn clean_keep_sysroot_preserves_sysroot_only() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("build");
        fs::create_dir_all(build.join("sysroot/x86_64")).unwrap();
        fs::write(build.join("sysroot/x86_64/stamp"), b"v1").unwrap();
        fs::create_dir_all(build.join("cross/x/y")).unwrap();
        fs::create_dir_all(build.join("host/foo")).unwrap();
        let layout = BuildLayout::new(&build, "demo");

        clean(&layout, true).expect("clean ok");
        assert!(
            build.join("sysroot/x86_64/stamp").exists(),
            "sysroot must be preserved"
        );
        assert!(!build.join("cross").exists(), "cross must be gone");
        assert!(!build.join("host").exists(), "host must be gone");
    }

    #[test]
    fn clean_keep_sysroot_retains_sysroot_records() {
        use crate::cache::{FingerprintStore, RecordInput};

        let tmp = tempfile::tempdir().expect("tempdir");
        let layout = BuildLayout::new(tmp.path(), "t");
        let store = FingerprintStore::new(layout.fingerprint_dir(), Vec::new());
        let out = tmp.path().join("out");
        fs::write(&out, b"x").unwrap();
        let record = |key: &str, stderr: &[u8]| {
            store
                .record(RecordInput {
                    key,
                    command: [1; 32],
                    toolchain: [2; 32],
                    declared: &[],
                    discovered: &[],
                    env: BTreeMap::new(),
                    outputs: std::slice::from_ref(&out),
                    started_at: std::time::SystemTime::now(),
                    stderr,
                    data: None,
                })
                .unwrap()
        };
        record("sysroot:x86_64", b"");
        record("sysroot:x86_64:core", b"warning\n");
        record("image:boot", b"");
        record("crate:cross:kernel:dev:x86_64", b"warning\n");

        crate::clean(&layout, true).unwrap();

        let mut left: Vec<String> = fs::read_dir(layout.fingerprint_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(
            left.iter().all(|n| n.starts_with("sysroot_")),
            "only sysroot records may survive: {left:?}"
        );
        assert!(store.record_path("sysroot:x86_64").exists());
        assert!(store.record_path("sysroot:x86_64:core").exists());
    }

    #[test]
    fn clean_on_missing_root_is_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("never-existed");
        let layout = BuildLayout::new(&build, "demo");
        clean(&layout, false).expect("clean of missing root must succeed");
        clean(&layout, true).expect("clean --keep-sysroot of missing root must succeed");
    }

    #[test]
    fn clean_on_empty_dir_is_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let build = tmp.path().join("build");
        fs::create_dir_all(&build).unwrap();
        let layout = BuildLayout::new(&build, "demo");
        clean(&layout, true).expect("clean ok on empty");
        // The empty directory itself remains because we only iterate children.
        assert!(build.exists());
    }

    #[test]
    fn configure_writes_json_and_stub() {
        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().to_path_buf();
        let build_root = project_root.join("build");
        let ctx = make_ctx(&build_root);

        let mut model = BuildModel::default();
        let (th, _) = model.targets.insert(
            "x86_64-unknown-none".into(),
            TargetDef {
                name: "x86_64-unknown-none".into(),
                spec: "x86_64-unknown-none".into(),
                builtin: true,
                build_std: false,
                panic_strategy: Some(PanicStrategy::Abort),
                rustc_flags: Vec::new(),
                span: None,
            },
        );
        let resolved = ResolvedConfig {
            project: ProjectDef {
                name: "demo".into(),
                version: "0.1.0".into(),
                config_crate_name: None,
                cfg_prefix: None,
                config_override_file: None,
                default_profile: None,
            },
            profile: ResolvedProfile {
                name: "dev".into(),
                target: quon_model::TargetSpec::Cross(th),
                opt_level: quon_model::OptLevel::Zero,
                debug_info: false,
                debug_assertions: true,
                overflow_checks: true,
                lto: None,
                run_binary: None,
                runner: None,
                test_runner: None,
                qemu_memory: None,
                qemu_cores: None,
                qemu_extra_args: Vec::new(),
                qemu_boot_mode: None,
                test_timeout: None,
            },
            options: BTreeMap::new(),
            crates: Vec::new(),
            build_dir: build_root.clone(),
            project_root: project_root.clone(),
        };

        configure(&ctx, &model, &resolved, None).expect("configure ok");

        // JSON exists at default path and parses.
        let rp = project_root.join("rust-project.json");
        assert!(rp.exists());
        let parsed: serde_json::Value =
            serde_json::from_reader(fs::File::open(&rp).unwrap()).expect("valid json");
        assert!(parsed["crates"].is_array());

        // Stub exists at the generated config crate location.
        let stub = ctx.layout.generated_config_crate_dir().join("src/lib.rs");
        assert!(stub.exists(), "stub lib.rs must be created");
        let contents = fs::read_to_string(&stub).unwrap();
        assert!(contents.contains("Generated config crate stub"));
        assert!(contents.contains("#![no_std]"));
    }

    #[test]
    fn configure_does_not_overwrite_existing_stub() {
        let tmp = tempfile::tempdir().unwrap();
        let project_root = tmp.path().to_path_buf();
        let build_root = project_root.join("build");
        let ctx = make_ctx(&build_root);

        // Pre-create a real generated lib.rs (simulating a prior `quon build`).
        let stub_dir = ctx.layout.generated_config_crate_dir().join("src");
        fs::create_dir_all(&stub_dir).unwrap();
        let stub_path = stub_dir.join("lib.rs");
        fs::write(&stub_path, b"// REAL CONTENT\npub const X: u32 = 1;").unwrap();

        let mut model = BuildModel::default();
        let (th, _) = model.targets.insert(
            "x86_64-unknown-none".into(),
            TargetDef {
                name: "x86_64-unknown-none".into(),
                spec: "x86_64-unknown-none".into(),
                builtin: true,
                build_std: false,
                panic_strategy: Some(PanicStrategy::Abort),
                rustc_flags: Vec::new(),
                span: None,
            },
        );
        let resolved = ResolvedConfig {
            project: ProjectDef {
                name: "demo".into(),
                version: "0.1.0".into(),
                config_crate_name: None,
                cfg_prefix: None,
                config_override_file: None,
                default_profile: None,
            },
            profile: ResolvedProfile {
                name: "dev".into(),
                target: quon_model::TargetSpec::Cross(th),
                opt_level: quon_model::OptLevel::Zero,
                debug_info: false,
                debug_assertions: true,
                overflow_checks: true,
                lto: None,
                run_binary: None,
                runner: None,
                test_runner: None,
                qemu_memory: None,
                qemu_cores: None,
                qemu_extra_args: Vec::new(),
                qemu_boot_mode: None,
                test_timeout: None,
            },
            options: BTreeMap::new(),
            crates: Vec::new(),
            build_dir: build_root.clone(),
            project_root: project_root.clone(),
        };

        configure(&ctx, &model, &resolved, None).expect("configure ok");

        let contents = fs::read_to_string(&stub_path).unwrap();
        assert_eq!(
            contents, "// REAL CONTENT\npub const X: u32 = 1;",
            "configure must not clobber an existing config crate lib.rs"
        );
    }
}
