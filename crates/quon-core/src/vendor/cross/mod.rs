//! Cross-target vendored builds.
//!
//! Whereas the host pipeline (in [`super::cargo_cmd`]) lets cargo do
//! the entire compile, the cross pipeline drives `rustc` directly so
//! the resulting `.rlib`s link against quon's per-target sysroot
//! rather than the system `core`/`alloc`. The two pipelines share
//! `cargo vendor` for dependency fetch and `cargo metadata` for graph
//! resolution, but diverge at compile time.
//!
//! Cargo provides locked source locations. The generated workspace then
//! uses the same package loader and host/target feature resolver as a user's
//! Cargo workspace. Only the final adapter to vendor job descriptors differs.

pub mod context;
pub mod graph;

use crate::compile::RustcInfo;
use crate::compile::layout::BuildLayout;
use crate::error::{Diagnostic, Error, Result};
use crate::manifest::platform::{self, ProbeTarget};
use crate::vendor::cargo_cmd::{self, VendorFlags};
use crate::vendor::manifest_gen;
use quon_model::{BuildModel, ExternalDepDef, Handle, TargetDef, TargetSpec};
use std::collections::BTreeMap;
use std::path::Path;

/// Group cross-tagged external deps by their target handle. Host-tagged
/// deps are filtered out — those go through the host pipeline in
/// [`super::vendor_sync`]. Iteration order on the returned map is
/// `Handle<TargetDef>` order (insertion order in the model arena),
/// which is stable per model.
fn group_cross_deps(
    model: &BuildModel,
) -> BTreeMap<Handle<TargetDef>, Vec<Handle<ExternalDepDef>>> {
    let mut by_target: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for (dep_handle, def) in model.external_deps.iter() {
        if let TargetSpec::Cross(target) = def.target {
            by_target.entry(target).or_default().push(dep_handle);
        }
    }
    by_target
}

/// Run `cargo vendor` for each cross target's per-target scratch
/// workspace. Intended to be called by the `quon vendor` CLI after
/// the host-pipeline [`super::vendor_sync`] has populated
/// `<project>/vendor/`.
///
/// For each target with at least one cross-tagged dep:
///
/// 1. Write the scratch workspace at
///    `<build>/vendor-workspaces/<target>/` via [`manifest_gen::write_vendor_workspace`]
///    (with a `TargetSpec::Cross(handle)` filter so only this target's
///    deps appear in the manifest).
/// 2. Invoke `cargo vendor` into `<scratch>/vendor/`.
///
/// Each cross target gets its own vendor tree (rather than sharing the
/// project-root `<project>/vendor/`) — two cross targets can legitimately
/// resolve the same crate at different versions, and a shared tree
/// would have one overwriting the other on every vendor run. Disk cost
/// is acceptable for the MVP — most embedded projects have a small
/// cross-target dep set; see the design doc's "vendor per workspace"
/// section.
///
/// Models with no cross-tagged deps return immediately without
/// spawning cargo, so host-only projects pay zero overhead.
pub fn populate_cross_vendor_workspaces(
    model: &BuildModel,
    layout: &BuildLayout,
    opts: super::VendorOptions,
) -> Result<()> {
    let by_target = group_cross_deps(model);
    if by_target.is_empty() {
        return Ok(());
    }
    let flags = VendorFlags {
        offline: opts.offline,
    };
    for target_handle in by_target.keys() {
        let target = model.targets.get(*target_handle).ok_or_else(|| {
            Error::Compile(format!(
                "vendor: external dep references target handle {target_handle:?} \
                 not present in model.targets",
            ))
        })?;
        let scratch = layout.vendor_workspace_for_target(&target.name);
        manifest_gen::write_vendor_workspace(
            &scratch,
            &model.external_deps,
            TargetSpec::Cross(*target_handle),
        )?;
        let vendor_dir = scratch.join("vendor");
        cargo_cmd::run_cargo_vendor(&scratch, &vendor_dir, flags)?;
    }
    Ok(())
}

/// Build a [`context::VendorBuildContext`] by reading the per-target
/// scratch workspaces populated by
/// [`populate_cross_vendor_workspaces`]. Intended to be called from
/// the build pipeline (replaces the empty
/// `VendorBuildContext::new()` placeholder in `build_with_workers`).
///
/// For each target with cross-tagged deps:
///
/// 1. Invoke `cargo metadata --frozen --offline` against the scratch.
///    `--offline` is hard-coded here (rather than threaded from a
///    `VendorOptions`) because by build time, all network work
///    happened during `quon vendor`; if cargo would need the network
///    now, the user's vendor state is broken and we want a hard error
///    rather than a silent fetch.
/// 2. Load its manifests and resolve its feature domains with the shared
///    workspace loader and resolver. Cargo metadata supplies source locations.
/// 3. Adapt the resolved units through [`graph::build_vendor_nodes`].
/// 4. Register every build with the returned context. A host unit
///    that an earlier target registered identically is reused.
///
/// Models with no cross-tagged deps short-circuit and return an empty
/// context without spawning cargo, so host-only projects pay no
/// build-time overhead either.
///
/// # Errors
///
/// - The scratch workspace doesn't exist (user hasn't run
///   `quon vendor` since adding cross deps): diagnostic includes the
///   expected path and a "run `quon vendor`" hint.
/// - `cargo metadata` fails or produces non-parseable JSON.
/// - Two cross workspaces register different host units under the same
///   name, typically a proc macro resolved at different versions or
///   features per cross target. Surfaced verbatim from
///   [`context::VendorBuildContext::add`].
pub fn build_cross_vendor_context(
    model: &BuildModel,
    layout: &BuildLayout,
    rustc_info: &RustcInfo,
    project_root: &Path,
) -> Result<context::VendorBuildContext> {
    let mut ctx = context::VendorBuildContext::new();
    let by_target = group_cross_deps(model);
    if by_target.is_empty() {
        return Ok(ctx);
    }
    let flags = VendorFlags { offline: true };
    for target_handle in by_target.keys() {
        let target = model.targets.get(*target_handle).ok_or_else(|| {
            Error::Compile(format!(
                "vendor: external dep references target handle {target_handle:?} \
                 not present in model.targets",
            ))
        })?;
        let scratch = layout.vendor_workspace_for_target(&target.name);
        if !scratch.join("Cargo.toml").exists() {
            return Err(Error::Diagnostics(vec![
                Diagnostic::error(format!(
                    "cross vendor workspace for target '{}' is missing",
                    target.name,
                ))
                .with_note(format!("expected at {}", scratch.display()))
                .with_note("run `quon vendor` to populate it"),
            ]));
        }
        let vendor_dir = scratch.join("vendor");
        let json = cargo_cmd::run_cargo_metadata(&scratch, &vendor_dir, flags)?;
        let platform = platform::probe_with_flags(
            rustc_info,
            &ProbeTarget::for_target(target, project_root),
            &target.rustc_flags,
            Some(&layout.target_cfg_cache()),
        )?;
        // Build-dependency edges are matched against the host, where
        // build scripts run.
        let host = platform::probe(
            rustc_info,
            &ProbeTarget::Host,
            Some(&layout.target_cfg_cache()),
        )?;
        let sources = crate::manifest::sources::parse_metadata_sources(json.as_bytes())?;
        let sources =
            crate::manifest::sources::RegistrySources::new(sources.registry, "run `quon vendor`")
                .with_git(sources.git);
        let set = crate::manifest::workspace::load_workspace(&scratch, &sources)?;
        let root = set
            .member(manifest_gen::WORKSPACE_PACKAGE_NAME)
            .ok_or_else(|| {
                Error::Compile(format!(
                    "vendor workspace {} has no generated root",
                    scratch.display()
                ))
            })?;
        // Explicit dependencies are library inputs. Reject bin-only roots
        // instead of letting the shared resolver silently omit their edges.
        for dep in &set.packages[root].deps {
            if let crate::manifest::workspace::DepTarget::Resolved(index) = dep.target
                && set.packages[index].lib.is_none()
            {
                return Err(Error::Compile(format!(
                    "vendored dependency {} declares no library target",
                    set.packages[index].id
                )));
            }
        }
        let domain = crate::manifest::resolve::Domain::Target(target.name.clone());
        let platforms = BTreeMap::from([
            (domain.clone(), platform),
            (crate::manifest::resolve::Domain::Host, host),
        ]);
        let roots = [crate::manifest::resolve::Root {
            package: root,
            domain,
            features: Vec::new(),
            default_features: true,
        }];
        let graph = crate::manifest::resolve::resolve(
            &set,
            &roots,
            &[],
            &platforms,
            &rustc_info.host_triple,
        )?;
        for build in graph::build_vendor_nodes(&graph, *target_handle)? {
            add_unit(&mut ctx, build).map_err(|e| {
                Error::Diagnostics(vec![Diagnostic::error(format!(
                    "duplicate vendor build registration for target '{}': {e}",
                    target.name,
                ))])
            })?;
        }
    }
    Ok(ctx)
}

/// Register one unit, reusing an identical host unit that an earlier
/// cross target already registered.
///
/// Each cross target is resolved separately, so two targets that use
/// the same proc macro both produce its host closure. When the two host
/// units match exactly (version, features, deps), building it once is
/// correct. When they differ, the `DuplicateKey` error stays: picking
/// one would silently build a proc macro with the other target's
/// features. Cross targets still resolve independently; merging their host
/// closures needs a separate feature-unification policy.
fn add_unit(
    ctx: &mut context::VendorBuildContext,
    build: graph::VendorCrateBuild,
) -> std::result::Result<(), context::ContextError> {
    if build.target == TargetSpec::Host
        && let Some(existing) = ctx.lookup(TargetSpec::Host, &build.cargo_target_name)
        && ctx.get(existing) == Some(&build)
    {
        return Ok(());
    }
    ctx.add(build).map(|_| ())
}

// -------------------- tests --------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::layout::BuildLayout;
    use crate::error::Error;
    use quon_model::{BuildModel, DepSource, ExternalDepDef, PanicStrategy, TargetDef};

    /// Never spawned: every test here fails or returns before the cfg
    /// probe runs.
    fn fake_rustc() -> RustcInfo {
        RustcInfo {
            rustc_path: "/nonexistent/rustc".into(),
            rustc_arg: "rustc".into(),
            version: "rustc 0.0.0".into(),
            host_triple: "x86_64-unknown-linux-gnu".into(),
            commit_hash: None,
            release: "0.0.0".into(),
            sysroot: "/nonexistent".into(),
            rust_src: None,
            mtime_ns: 0,
        }
    }

    fn empty_model() -> BuildModel {
        BuildModel::default()
    }

    fn model_with_cross_target_and_dep() -> (BuildModel, Handle<TargetDef>) {
        let mut model = BuildModel::default();
        let (target, _) = model.targets.insert(
            "kernel".into(),
            TargetDef {
                name: "kernel".into(),
                spec: "x86_64-unknown-none".into(),
                builtin: true,
                build_std: false,
                panic_strategy: Some(PanicStrategy::Abort),
                rustc_flags: Vec::new(),
                span: None,
            },
        );
        model.external_deps.insert(
            "bitflags".into(),
            ExternalDepDef {
                name: "bitflags".into(),
                source: DepSource::CratesIo {
                    version: "2.11.0".into(),
                },
                features: Vec::new(),
                default_features: true,
                cfg_flags: Vec::new(),
                rustc_flags: Vec::new(),
                target: TargetSpec::Cross(target),
                span: None,
            },
        );
        (model, target)
    }

    fn layout(tmp: &std::path::Path) -> BuildLayout {
        BuildLayout::new(tmp.join("build"), "testproj")
    }

    #[test]
    fn group_cross_deps_skips_host_targeted_entries() {
        let mut model = BuildModel::default();
        let (target, _) = model.targets.insert(
            "kernel".into(),
            TargetDef {
                name: "kernel".into(),
                spec: "x86_64-unknown-none".into(),
                builtin: true,
                build_std: false,
                panic_strategy: None,
                rustc_flags: Vec::new(),
                span: None,
            },
        );
        // Host-tagged dep must NOT appear in the cross grouping.
        model.external_deps.insert(
            "host-dep".into(),
            ExternalDepDef {
                name: "host-dep".into(),
                source: DepSource::CratesIo {
                    version: "1.0.0".into(),
                },
                features: Vec::new(),
                default_features: true,
                cfg_flags: Vec::new(),
                rustc_flags: Vec::new(),
                target: TargetSpec::Host,
                span: None,
            },
        );
        // Cross-tagged dep MUST appear.
        model.external_deps.insert(
            "cross-dep".into(),
            ExternalDepDef {
                name: "cross-dep".into(),
                source: DepSource::CratesIo {
                    version: "2.0.0".into(),
                },
                features: Vec::new(),
                default_features: true,
                cfg_flags: Vec::new(),
                rustc_flags: Vec::new(),
                target: TargetSpec::Cross(target),
                span: None,
            },
        );
        let grouped = group_cross_deps(&model);
        assert_eq!(grouped.len(), 1, "host dep must not appear");
        assert!(grouped.contains_key(&target));
        assert_eq!(grouped[&target].len(), 1);
    }

    #[test]
    fn build_cross_vendor_context_for_host_only_model_returns_empty_without_cargo() {
        // Host-only models must short-circuit before any cargo
        // invocation — proves the "zero overhead for projects without
        // cross deps" invariant.
        let tmp = tempfile::tempdir().expect("tempdir");
        let model = empty_model();
        let layout = layout(tmp.path());
        let ctx =
            build_cross_vendor_context(&model, &layout, &fake_rustc(), tmp.path()).expect("ok");
        assert!(ctx.is_empty());
        // Crucially, no scratch workspace was created.
        assert!(
            !tmp.path().join("build/vendor-workspaces").exists(),
            "no cargo work should happen for host-only models",
        );
    }

    #[test]
    fn populate_cross_vendor_workspaces_for_host_only_model_is_noop() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let model = empty_model();
        let layout = layout(tmp.path());
        populate_cross_vendor_workspaces(&model, &layout, super::super::VendorOptions::default())
            .expect("ok");
        assert!(!tmp.path().join("build/vendor-workspaces").exists());
    }

    #[test]
    fn build_cross_vendor_context_errors_with_hint_when_workspace_missing() {
        // A model declaring a cross dep without a populated scratch
        // workspace must produce a helpful diagnostic, not a generic
        // "cargo metadata failed" message.
        let tmp = tempfile::tempdir().expect("tempdir");
        let (model, _) = model_with_cross_target_and_dep();
        let layout = layout(tmp.path());
        let err = build_cross_vendor_context(&model, &layout, &fake_rustc(), tmp.path())
            .expect_err("must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("missing"),
            "diagnostic should call out the missing workspace: {msg}",
        );
        assert!(
            msg.contains("quon vendor"),
            "diagnostic should hint at the fix: {msg}",
        );
        assert!(
            msg.contains("kernel"),
            "diagnostic should name the target: {msg}",
        );
    }

    #[test]
    fn build_cross_vendor_context_errors_when_target_handle_dangling() {
        // Synthesise an external dep whose target handle index doesn't
        // exist in model.targets. This shouldn't happen in well-formed
        // models (the resolver wires handles correctly), but the
        // function must surface it as a Compile error rather than
        // panicking on the arena lookup.
        let mut model = BuildModel::default();
        // Dangling handle — never inserted.
        let dangling = Handle::<TargetDef>::new(42);
        model.external_deps.insert(
            "x".into(),
            ExternalDepDef {
                name: "x".into(),
                source: DepSource::CratesIo {
                    version: "1.0.0".into(),
                },
                features: Vec::new(),
                default_features: true,
                cfg_flags: Vec::new(),
                rustc_flags: Vec::new(),
                target: TargetSpec::Cross(dangling),
                span: None,
            },
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let layout = layout(tmp.path());
        let err = build_cross_vendor_context(&model, &layout, &fake_rustc(), tmp.path())
            .expect_err("must fail");
        match err {
            Error::Compile(msg) => assert!(
                msg.contains("not present in model.targets"),
                "unexpected diagnostic: {msg}",
            ),
            other => panic!("wrong variant: {other:?}"),
        }
    }

    fn host_unit(features: &[&str]) -> graph::VendorCrateBuild {
        graph::VendorCrateBuild {
            crate_id: graph::CrateId {
                name: "derive".into(),
                version: "1.0.0".into(),
            },
            cargo_target_name: "derive".into(),
            target: TargetSpec::Host,
            kind: graph::CrateKind::ProcMacro,
            manifest_dir: "/vendor/derive-1.0.0".into(),
            lib_path: "/vendor/derive-1.0.0/src/lib.rs".into(),
            edition: "2021".into(),
            features: features.iter().map(|f| f.to_string()).collect(),
            deps: Vec::new(),
            build_script: None,
        }
    }

    #[test]
    fn add_unit_reuses_identical_host_unit_from_another_target() {
        let mut ctx = context::VendorBuildContext::new();
        add_unit(&mut ctx, host_unit(&["full"])).expect("first target");
        add_unit(&mut ctx, host_unit(&["full"])).expect("second target reuses");
        assert_eq!(ctx.len(), 1);
    }

    #[test]
    fn add_unit_rejects_host_unit_that_differs_between_targets() {
        let mut ctx = context::VendorBuildContext::new();
        add_unit(&mut ctx, host_unit(&["full"])).expect("first target");
        let err = add_unit(&mut ctx, host_unit(&[])).expect_err("features differ");
        assert!(matches!(err, context::ContextError::DuplicateKey { .. }));
    }
}
