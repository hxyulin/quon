//! End-to-end CLI tests for `quon test`'s integration and boot tests
//! against the `cargo-tests` fixture. `--dry-run` and `--no-build` skip the build, and a script
//! stands in for QEMU, so these need neither a bare-metal toolchain nor
//! QEMU. Stub OVMF files satisfy the UEFI firmware lookup. The one
//! test that builds is `#[ignore]`d, like the other build tests.

#![cfg(unix)]

mod support;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

fn setup_fixture() -> (TempDir, PathBuf) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/cargo-tests")
        .canonicalize()
        .expect("fixture exists");
    let tmp = tempfile::tempdir().expect("create tempdir");
    let dst = tmp.path().join("cargo-tests");
    copy_dir_all(&src, &dst).expect("copy fixture into tempdir");
    fs::write(dst.join("OVMF_CODE.fd"), b"fake code").unwrap();
    fs::write(dst.join("OVMF_VARS.fd"), b"fake vars").unwrap();
    (tmp, dst)
}

fn copy_dir_all(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        if entry.file_name() == "build" {
            continue;
        }
        let to = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

fn quon(fixture: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_quon"))
        .current_dir(fixture)
        .env("OVMF_CODE", fixture.join("OVMF_CODE.fd"))
        .env("OVMF_VARS", fixture.join("OVMF_VARS.fd"))
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn quon")
}

/// Point the fixture's QEMU at a script that exits 1 when its argv
/// names the `fails` test and 33, the success status, otherwise.
fn use_fake_qemu(fixture: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = fixture.join("fake-qemu");
    fs::write(
        &script,
        "#!/bin/sh\ncase \"$*\" in *fails*) exit 1 ;; esac\nexit 33\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let rs = fixture.join("quon.rs");
    let text = fs::read_to_string(&rs).unwrap();
    fs::write(
        &rs,
        text.replace("qemu-system-x86_64", script.to_str().unwrap()),
    )
    .unwrap();
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The normal command deliberately fails. Each test command prints its
/// identity and exits with a different configured success status.
fn use_separate_test_runner(fixture: &Path) {
    let path = fixture.join("quon.rs");
    let original = fs::read_to_string(&path).unwrap();
    let replacement = r#"
    let normal = q.add(Command::new(["sh", "-c", "echo NORMAL_RUN; exit 3"]));
    let tests = q.add(Command::new(["sh", "-c", "echo TEST_ROOT; exit 7"]).success_exit_code(7));
    q.run(&kernel).runner(&normal);
    q.add(Profile::dev().test_runner(&tests));
"#;
    let text = original.replace("    q.run(&kernel).runner(&qemu);", replacement);
    assert_ne!(text, original, "fixture declares its run entry");
    fs::write(path, text).unwrap();
}

#[test]
fn test_runner_overrides_normal_runner_and_is_inherited_by_boot_profiles() {
    let (_tmp, fixture) = setup_fixture();
    use_separate_test_runner(&fixture);
    let output = quon(&fixture, &["test", "--no-build"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().filter(|line| *line == "TEST_ROOT").count(),
        3,
        "{stdout}"
    );
    assert!(!stdout.contains("NORMAL_RUN"), "{stdout}");
    assert!(stderr(&output).contains("integration 2 of 2, boot 1 of 1"));

    let output = quon(&fixture, &["run", "--no-build"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("NORMAL_RUN"));
    assert!(
        stderr(&output).contains("exited with status 3"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn child_profile_can_override_its_inherited_test_runner() {
    let (_tmp, fixture) = setup_fixture();
    use_separate_test_runner(&fixture);
    let path = fixture.join("quon.rs");
    let original = fs::read_to_string(&path).unwrap();
    let text = original.replace(
        "let test = q.add(Profile::new(\"test\").inherits(&dev));",
        r#"let child = q.add(Command::new(["sh", "-c", "echo TEST_CHILD; exit 9"]).success_exit_code(9));
    let test = q.add(Profile::new("test").inherits(&dev).test_runner(&child));"#,
    );
    assert_ne!(text, original, "fixture declares its boot profile");
    fs::write(path, text).unwrap();
    let output = quon(&fixture, &["test", "--no-build"]);
    assert!(output.status.success(), "{}", stderr(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().filter(|line| *line == "TEST_ROOT").count(),
        2,
        "{stdout}"
    );
    assert_eq!(
        stdout.lines().filter(|line| *line == "TEST_CHILD").count(),
        1,
        "{stdout}"
    );
}

#[test]
fn test_runner_can_be_used_without_a_normal_runner() {
    let (_tmp, fixture) = setup_fixture();
    use_separate_test_runner(&fixture);
    let path = fixture.join("quon.rs");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        path,
        text.replace("q.run(&kernel).runner(&normal);", "q.run(&kernel);"),
    )
    .unwrap();
    let output = quon(&fixture, &["test", "--no-build"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("integration 2 of 2, boot 1 of 1"));
    let output = quon(&fixture, &["run", "--dry-run"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("profile 'dev' has no runner"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn dry_run_boots_each_test_from_its_own_esp() {
    let (_tmp, fixture) = setup_fixture();
    let out = quon(&fixture, &["test", "--dry-run"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 3, "one command per test: {stdout}");
    assert!(lines[0].contains("esp/default.tests/boot"), "{}", lines[0]);
    assert!(lines[1].contains("esp/default.tests/fails"), "{}", lines[1]);
    // The boot test boots the `test` profile's own ESP.
    assert!(lines[2].contains("/test/esp/default"), "{}", lines[2]);
    assert!(!lines[2].contains("default.tests"), "{}", lines[2]);
}

#[test]
fn reports_each_test_and_fails_when_one_fails() {
    let (_tmp, fixture) = setup_fixture();
    use_fake_qemu(&fixture);
    let out = quon(&fixture, &["test", "--no-build"]);
    let err = stderr(&out);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("integration test boot ... ok"), "{err}");
    assert!(
        err.contains("integration test fails ... FAILED (runner 'qemu' exited with 1)"),
        "{err}"
    );
    // A failure does not stop the later runs.
    assert!(err.contains("boot test smoke ... ok"), "{err}");
    assert!(
        err.contains("1 of 3 test runs failed (passed: integration 1 of 2, boot 1 of 1)"),
        "{err}"
    );
}

#[test]
fn kind_flags_select_what_runs() {
    let (_tmp, fixture) = setup_fixture();
    use_fake_qemu(&fixture);
    let out = quon(&fixture, &["test", "--no-build", "--boot"]);
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("boot test smoke ... ok"), "{err}");
    assert!(!err.contains("integration test"), "{err}");
    assert!(
        err.contains("test result: ok. passed: boot 1 of 1"),
        "{err}"
    );
}

#[test]
fn filter_selects_tests_by_name() {
    let (_tmp, fixture) = setup_fixture();
    use_fake_qemu(&fixture);
    let out = quon(&fixture, &["test", "--no-build", "boot"]);
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("integration test boot ... ok"), "{err}");
    assert!(!err.contains("test fails"), "{err}");
    assert!(!err.contains("smoke"), "{err}");
    assert!(
        err.contains("test result: ok. passed: integration 1 of 1"),
        "{err}"
    );
}

#[test]
fn direct_boot_passes_the_test_binary_as_the_kernel() {
    let (_tmp, fixture) = setup_fixture();
    let out = quon(&fixture, &["test", "--dry-run", "--direct", "boot"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let args: Vec<&str> = stdout.split_whitespace().collect();
    let kernel = args
        .windows(2)
        .find(|w| w[0] == "-kernel")
        .map(|w| w[1])
        .expect("-kernel in direct mode");
    assert!(kernel.ends_with("/final/boot"), "{kernel}");
}

/// Whether any file under `dir` has `needle` in its name.
fn has_file_named(dir: &Path, needle: &str) -> bool {
    fs::read_dir(dir).unwrap().any(|e| {
        let e = e.unwrap();
        e.file_name().to_string_lossy().contains(needle)
            || (e.file_type().unwrap().is_dir() && has_file_named(&e.path(), needle))
    })
}

/// The `boot` test uses the kernel's dev-dependency `testkit`.
/// `quon build` leaves it out; `quon test` builds it and links it
/// into the test.
#[test]
#[ignore]
fn test_links_a_dev_dependency_the_build_leaves_out() {
    if !support::rustc_available("test_links_a_dev_dependency_the_build_leaves_out") {
        return;
    }
    let (_tmp, fixture) = setup_fixture();
    support::seed_sysroot(&fixture);
    use_fake_qemu(&fixture);

    let out = quon(&fixture, &["build"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let build = fixture.join("build");
    assert!(
        !has_file_named(&build, "testkit"),
        "quon build built testkit"
    );

    let out = quon(&fixture, &["test", "boot"]);
    let err = stderr(&out);
    assert!(out.status.success(), "{err}");
    assert!(err.contains("integration test boot ... ok"), "{err}");
    assert!(
        has_file_named(&build, "testkit"),
        "quon test did not build testkit"
    );
}

#[test]
fn quon_run_ignores_the_tests() {
    let (_tmp, fixture) = setup_fixture();
    let out = quon(&fixture, &["run", "--dry-run"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("esp/default"), "{stdout}");
    assert!(!stdout.contains("default.tests"), "{stdout}");
}
