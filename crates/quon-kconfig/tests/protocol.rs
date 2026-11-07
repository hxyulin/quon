//! Exercise the executable and the engine's client without compiling a project.

use quon_model::ConfigValue;
use quon_model::config_frontend::{Request, Response, VERSION};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const PLUGIN: &str = env!("CARGO_BIN_EXE_quon-kconfig");

fn invoke(request: &[u8]) -> Output {
    let mut child = Command::new(PLUGIN)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(request).unwrap();
    child.wait_with_output().unwrap()
}

fn load(path: &Path) -> quon_core::Result<quon_model::config_frontend::Declarations> {
    temp_env::with_var("QUON_KCONFIG", Some(PLUGIN), || {
        quon_core::kconfig::load_kconfig(path)
    })
}

#[test]
fn client_loads_nested_files_and_observes_edits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.kconfig");
    let nested = dir.path().join("nested.kconfig");
    std::fs::write(
        &root,
        "source \"./nested.kconfig\"\npreset \"debug\" { DEBUG = true }",
    )
    .unwrap();
    std::fs::write(&nested, "config DEBUG: bool { default = false }").unwrap();

    let loaded = load(&root).unwrap();
    assert_eq!(loaded.options["DEBUG"].default, ConfigValue::Bool(false));
    assert!(loaded.presets.contains_key("debug"));
    let mut expected = vec![root.canonicalize().unwrap(), nested.canonicalize().unwrap()];
    expected.sort();
    assert_eq!(loaded.inputs, expected);
    assert_eq!(
        loaded.options["DEBUG"].span.as_ref().unwrap().file,
        nested.canonicalize().unwrap()
    );

    std::fs::write(&nested, "config DEBUG: bool { default = true }").unwrap();
    assert_eq!(
        load(&root).unwrap().options["DEBUG"].default,
        ConfigValue::Bool(true)
    );
}

#[test]
fn client_preserves_source_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root.kconfig");
    let nested = dir.path().join("nested.kconfig");
    std::fs::write(&root, "source \"./nested.kconfig\"").unwrap();
    std::fs::write(&nested, "config BROKEN: bool { default = @ }").unwrap();
    let quon_core::Error::Diagnostics(diagnostics) = load(&root).unwrap_err() else {
        panic!("expected source diagnostics");
    };
    assert!(!diagnostics.is_empty());
    assert_eq!(
        diagnostics[0].span.as_ref().unwrap().file,
        nested.canonicalize().unwrap()
    );
    assert!(diagnostics[0].message.contains('@'), "{diagnostics:?}");
}

#[test]
fn plugin_reports_missing_files_and_duplicate_options() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("missing.kconfig");
    assert!(
        load(&root)
            .unwrap_err()
            .to_string()
            .contains("missing.kconfig")
    );
    std::fs::write(&root, "config SAME: bool {}\nconfig SAME: bool {}").unwrap();
    let error = load(&root).unwrap_err().to_string();
    assert!(error.contains("SAME"), "{error}");
}

#[test]
fn plugin_rejects_incompatible_requests() {
    let output = invoke(
        &serde_json::to_vec(&Request {
            version: VERSION + 1,
            path: "/unused.kconfig".into(),
        })
        .unwrap(),
    );
    assert!(output.status.success());
    let response: Response = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response.version, VERSION);
    assert!(
        response.result.unwrap_err()[0]
            .message
            .contains("protocol version")
    );
}

#[test]
fn malformed_requests_fail_on_stderr() {
    let output = invoke(b"not json");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("quon-kconfig"));
}

#[test]
fn missing_plugin_names_the_file_and_installation() {
    let dir = tempfile::tempdir().unwrap();
    let error = temp_env::with_var("QUON_KCONFIG", Some(dir.path().join("no-plugin")), || {
        quon_core::kconfig::load_kconfig(&dir.path().join("options.kconfig")).unwrap_err()
    })
    .to_string();
    assert!(error.contains("options.kconfig"), "{error}");
    assert!(error.contains("cargo install"), "{error}");
    assert!(error.contains("QUON_KCONFIG"), "{error}");
}

#[cfg(unix)]
#[test]
fn client_rejects_invalid_responses_and_failed_plugins() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("frontend");
    for (body, expected) in [
        ("printf 'not json'", "invalid plugin response"),
        (
            "printf '%s' '{\"version\":2,\"result\":{\"Err\":[]}}'",
            "protocol version",
        ),
        (
            "printf '%s' '{\"version\":1,\"result\":{\"Err\":[]}}'",
            "without diagnostics",
        ),
        ("echo 'frontend exploded' >&2; exit 7", "frontend exploded"),
    ] {
        std::fs::write(&script, format!("#!/bin/sh\ncat >/dev/null\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = temp_env::with_var("QUON_KCONFIG", Some(&script), || {
            quon_core::kconfig::load_kconfig(&dir.path().join("root.kconfig")).unwrap_err()
        })
        .to_string();
        assert!(error.contains(expected), "{body}: {error}");
        assert!(error.contains("root.kconfig"), "{error}");
    }
}
