//! `quon fmt` — invoke `rustfmt` over every crate in the build model.
//!
//! Unlike `quon check` and `quon clippy`, `fmt` does **not** reuse
//! the per-crate `RustcCommandBuilder` flag assembly. Rustfmt has zero
//! flag overlap with rustc — it takes a list of source files plus an
//! `--edition` flag, nothing else quon would care about. Reusing the
//! builder for fmt would be machinery for its own sake.
//!
//! Instead this module:
//!
//! 1. Iterates `resolved.crates` in deterministic order, keeping the
//!    project's own crates: declared crates and Cargo workspace
//!    members. A registry or out-of-tree path dependency is someone
//!    else's source, as under `cargo fmt`, so it is left alone. Each
//!    directory is formatted once, though a package lowers to several
//!    crates (lib, bin, host-test copies).
//! 2. For each crate, walks its source root recursively to enumerate
//!    every `.rs` file (sorted, so the rustfmt invocation is
//!    deterministic).
//! 3. Spawns `rustfmt --edition=<e> [--check] file1 file2 …`.
//!
//! The rustfmt binary is resolved via `$RUSTFMT` first, then bare
//! `rustfmt` on `$PATH`. Resolving via the rustup-managed sibling of
//! `rustc` would require a rustc probe (which `quon fmt` otherwise
//! avoids), so we punt that to a future improvement.
//!
//! Project-level `rustfmt.toml` files are picked up automatically by
//! rustfmt itself when invoked from the project root.

use crate::error::{Diagnostic, Error, Result};
use quon_model::{BuildModel, ResolvedConfig};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Outcome of a `quon fmt` run.
#[derive(Debug, Clone, Default)]
pub struct FmtSummary {
    /// Number of crates that rustfmt processed cleanly. In `check`
    /// mode this counts crates that were already formatted.
    pub formatted: usize,
    /// Crate names that were skipped because they had no `.rs` files
    /// (typically a misconfigured `path =`).
    pub skipped: Vec<String>,
    /// Crate names whose files were unformatted (only populated in
    /// `check` mode — in non-check mode rustfmt rewrites them in
    /// place and the run is still considered "formatted").
    pub unformatted: Vec<String>,
}

/// Run `rustfmt` over every crate in `resolved.crates`.
///
/// `check_mode` mirrors `cargo fmt --check`: pass `--check` to
/// rustfmt and surface unformatted files as a non-success summary
/// (the function still returns `Ok(summary)` so callers can render
/// per-crate output; the CLI layer is responsible for translating a
/// non-empty `unformatted` list into a non-zero exit code).
pub fn run_fmt(
    model: &BuildModel,
    resolved: &ResolvedConfig,
    project_root: &Path,
    check_mode: bool,
) -> Result<FmtSummary> {
    let rustfmt = resolve_rustfmt();
    let mut summary = FmtSummary::default();
    let mut seen = BTreeSet::new();

    let mut crates = Vec::new();
    for crate_ref in &resolved.crates {
        let crate_def = model.crates.get(crate_ref.handle).ok_or_else(|| {
            Error::Compile(format!(
                "crate handle {:?} not found in build model",
                crate_ref.handle
            ))
        })?;
        if crate_def.is_project_crate {
            crates.push((
                crate_def.name.clone(),
                crate_def.path.clone(),
                crate_def.edition.clone(),
            ));
        }
    }
    let workspaces: BTreeSet<_> = model.cargo_builds.iter().map(|b| &b.workspace).collect();
    for workspace in workspaces {
        let metadata = crate::cargo::workspace_metadata(&project_root.join(workspace))?;
        for package in metadata
            .packages
            .iter()
            .filter(|p| metadata.workspace_members.contains(&p.id))
        {
            crates.push((
                package.name.to_string(),
                package
                    .manifest_path
                    .parent()
                    .expect("manifest parent")
                    .to_string(),
                package.edition.to_string(),
            ));
        }
    }
    for (name, path, edition) in crates {
        if !seen.insert((project_root.join(&path), edition.clone())) {
            continue;
        }

        // The crate root: directory the user wrote in `path =`. Source
        // files live somewhere under here. We don't reuse the per-
        // crate-type `src/main.rs` / `src/lib.rs` heuristic because we
        // want to format every .rs file the user has, not just the
        // entry point.
        let crate_dir = project_root.join(&path);
        if !crate_dir.is_dir() {
            return Err(Error::Compile(format!(
                "crate '{}': source path {} does not exist",
                name,
                crate_dir.display()
            )));
        }

        // Stable file order makes the invocation reproducible.
        let files = collect_rs_files(&crate_dir)?;
        if files.is_empty() {
            summary.skipped.push(name.clone());
            continue;
        }

        let mut cmd = Command::new(&rustfmt);
        cmd.current_dir(project_root).arg("--edition").arg(&edition);
        if check_mode {
            cmd.arg("--check");
        }
        for f in &files {
            cmd.arg(f);
        }

        let output = cmd.output().map_err(|e| {
            Error::Diagnostics(vec![
                Diagnostic::error(format!("failed to spawn rustfmt for crate '{}': {e}", name))
                    .with_note(format!(
                        "tried to invoke {} (set $RUSTFMT to override)",
                        rustfmt.display()
                    )),
            ])
        })?;

        if output.status.success() {
            summary.formatted += 1;
        } else if check_mode && output.status.code() == Some(1) && output.stderr.is_empty() {
            // A formatting diff is exit 1 without an error on stderr.
            // Preserve syntax and invocation errors in the other branch.
            summary.unformatted.push(name.clone());
        } else {
            // Preserve failures in either mode, including syntax errors.
            return Err(Error::Diagnostics(vec![
                Diagnostic::error(format!(
                    "rustfmt failed on crate '{}': exit={:?}",
                    name,
                    output.status.code()
                ))
                .with_note(format!(
                    "stderr:\n{}",
                    String::from_utf8_lossy(&output.stderr)
                )),
            ]));
        }
    }

    Ok(summary)
}

/// Resolve which `rustfmt` binary to invoke. Honors `$RUSTFMT` first
/// (matching cargo's convention) and falls back to bare `rustfmt` on
/// `$PATH`. The bare-name fallback relies on the OS to perform `$PATH`
/// lookup at spawn time.
fn resolve_rustfmt() -> PathBuf {
    if let Some(p) = std::env::var_os("RUSTFMT") {
        return PathBuf::from(p);
    }
    PathBuf::from("rustfmt")
}

/// Recursively collect source files in stable order and surface traversal errors.
fn collect_rs_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(dir).into_iter().filter_entry(|e| {
        e.depth() == 0 || {
            let name = e.file_name().to_string_lossy();
            !name.starts_with('.') && name != "target"
        }
    }) {
        let entry = entry.map_err(|e| Error::Io {
            path: e.path().unwrap_or(dir).to_path_buf(),
            source: std::io::Error::other(e.to_string()),
        })?;
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|e| e == "rs") {
            files.push(entry.into_path());
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn missing_source_directory_is_an_error() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing");
        let error = collect_rs_files(&missing).unwrap_err().to_string();
        assert!(error.contains("missing"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn check_mode_keeps_formatter_errors() {
        use quon_config::{Crate, Quon};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("app/src")).unwrap();
        fs::write(dir.path().join("app/src/lib.rs"), "").unwrap();
        let formatter = dir.path().join("rustfmt");
        fs::write(
            &formatter,
            "#!/bin/sh\necho 'syntax error in app/src/lib.rs' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&formatter, fs::Permissions::from_mode(0o755)).unwrap();
        let mut q = Quon::new();
        q.project("fmt-test", "0.1.0");
        q.add(Crate::new("app", "app", quon_model::CrateType::Lib));
        let (model, diagnostics) = quon_model::intern(q.into_raw().unwrap());
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let resolved = crate::config::resolve(&model, "dev", None, dir.path(), None).unwrap();
        let error = temp_env::with_var("RUSTFMT", Some(&formatter), || {
            run_fmt(&model, &resolved, dir.path(), true).unwrap_err()
        })
        .to_string();
        assert!(error.contains("syntax error in app/src/lib.rs"), "{error}");
    }

    #[test]
    fn collect_rs_files_finds_nested_sources() {
        let dir = tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("src/inner")).unwrap();
        fs::write(dir.path().join("src/lib.rs"), "// a").unwrap();
        fs::write(dir.path().join("src/inner/mod.rs"), "// b").unwrap();
        fs::write(dir.path().join("src/inner/util.rs"), "// c").unwrap();
        fs::write(dir.path().join("README.md"), "ignored").unwrap();
        let mut files = collect_rs_files(dir.path()).unwrap();
        files.sort();
        // Sorted by full path, not basename: `src/inner/...` comes
        // before `src/lib.rs` because "inner" < "lib" lexically.
        // Strip the tempdir prefix for a stable comparison.
        let rels: Vec<String> = files
            .iter()
            .map(|p| {
                p.strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            rels,
            vec!["src/inner/mod.rs", "src/inner/util.rs", "src/lib.rs"]
        );
    }

    #[test]
    fn collect_rs_files_skips_hidden_and_target_dirs() {
        let dir = tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join("target/debug/leftover.rs"), "skip").unwrap();
        fs::write(dir.path().join(".git/HEAD.rs"), "skip").unwrap();
        fs::write(dir.path().join("real.rs"), "keep").unwrap();
        let files = collect_rs_files(dir.path()).unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["real.rs"]);
    }

    #[test]
    fn resolve_rustfmt_env_var_then_default() {
        // `temp_env` serializes env mutation through a global mutex and
        // restores prior state on drop, so the two cases (set / unset)
        // can run safely under cargo's parallel test runner.
        let sentinel = "/totally/not/real/rustfmt-sentinel";
        temp_env::with_var("RUSTFMT", Some(sentinel), || {
            assert_eq!(resolve_rustfmt(), PathBuf::from(sentinel));
        });
        temp_env::with_var("RUSTFMT", None::<&str>, || {
            assert_eq!(resolve_rustfmt(), PathBuf::from("rustfmt"));
        });
    }
}
