//! End-to-end test for `quon init`: generate a `quon.rs` for a copy of
//! `examples/limine-kernel` with its own `quon.rs` removed, then build
//! it with the generated file.
//!
//! `#[ignore]`-gated like the other build tests: it needs rustc with the
//! `rust-src` component, and the build reads the `limine` crate from
//! Cargo's registry cache.

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use support::{copy_dir_all, repo_root, rustc_available, seed_sysroot};

/// `quon` run in `dir`. The tempdir is outside the repository, so its
/// `rust-toolchain.toml` does not apply; the child names the toolchain.
fn quon(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_quon"))
        .current_dir(dir)
        .env("RUSTUP_TOOLCHAIN", "nightly")
        .args(args)
        .output()
        .expect("spawn quon");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
#[ignore]
fn init_writes_a_quon_rs_that_builds_the_limine_example() {
    if !rustc_available("init_writes_a_quon_rs_that_builds_the_limine_example") {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path().join("limine-kernel");
    copy_dir_all(&repo_root().join("examples/limine-kernel"), &dir).expect("copy example");
    fs::remove_file(dir.join("quon.rs")).expect("remove quon.rs");

    // An explicit kernel target must leave this ordinary tool on the host.
    let tool = dir.join("crates/xtask");
    fs::create_dir_all(tool.join("src")).unwrap();
    fs::write(
        tool.join("Cargo.toml"),
        "[package]\nname='xtask'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    fs::write(tool.join("src/main.rs"), "#[cfg(target_os=\"none\")] compile_error!(\"host tool was cross-compiled\");\nfn main() {}\n").unwrap();
    let lock = dir.join("Cargo.lock");
    if lock.is_file() {
        use std::io::Write as _;
        fs::OpenOptions::new()
            .append(true)
            .open(&lock)
            .unwrap()
            .write_all(b"\n[[package]]\nname = \"xtask\"\nversion = \"0.1.0\"\n")
            .unwrap();
    }

    let (ok, _, stderr) = quon(
        &dir,
        &[
            "init",
            "--target",
            "x86_64-unknown-none",
            "--bootloader",
            "limine",
        ],
    );
    assert!(ok, "quon init failed:\n{stderr}");
    let text = fs::read_to_string(dir.join("quon.rs")).expect("read generated quon.rs");
    for line in [
        r#"q.project("limine-kernel", "0.1.0");"#,
        r#"q.default_target(&Target::builtin("x86_64-unknown-none"));"#,
        r#".linker_script("crates/kernel/kernel.ld")"#,
        r#".rustc_flag("-Crelocation-model=static"),"#,
        r#".add("limine.conf", "limine.conf")"#,
        r#".add(&kernel, "boot/kernel"),"#,
        r#".boot(BootMode::Uefi),"#,
        r#"q.run(&kernel).runner(&qemu);"#,
        r#"Package::new(name).target(&Target::host())"#,
    ] {
        assert!(text.contains(line), "missing `{line}` in:\n{text}");
    }

    // A second run refuses to overwrite the file.
    let (ok, _, stderr) = quon(&dir, &["init"]);
    assert!(!ok && stderr.contains("--force"), "{stderr}");

    seed_sysroot(&dir);
    let (ok, _, stderr) = quon(&dir, &["build"]);
    assert!(
        ok,
        "quon build with the generated quon.rs failed:\n{stderr}\n{text}"
    );
    assert!(
        dir.join("build/cross/x86_64-unknown-none/dev/esp/default/boot/kernel")
            .is_file(),
        "the ESP holds the kernel"
    );
    assert!(
        dir.join("build/cross/x86_64-unknown-none/dev/esp/default/limine.conf")
            .is_file()
    );
}

#[test]
#[ignore]
fn installed_targets_leave_host_tools_runnable_and_firmware_unassigned() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let files = [
        (
            "Cargo.toml",
            "[workspace]\nmembers=['xtask','firmware']\nresolver='2'\n",
        ),
        (
            "rust-toolchain.toml",
            "[toolchain]\nchannel='nightly'\ntargets=['thumbv7em-none-eabihf']\n",
        ),
        (
            "xtask/Cargo.toml",
            "[package]\nname='xtask'\nversion='0.1.0'\nedition='2024'\ndefault-run='worker'\n",
        ),
        ("xtask/src/main.rs", "fn main() {}\n"),
        (
            "xtask/src/bin/worker.rs",
            "fn main() { println!(\"host tool ran\"); }\n",
        ),
        (
            "firmware/Cargo.toml",
            "[package]\nname='firmware'\nversion='0.1.0'\nedition='2024'\n",
        ),
        (
            "firmware/src/main.rs",
            "#![no_std]\n#![no_main]\ncompile_error!(\"firmware must not build for the host\");\n",
        ),
    ];
    for (name, contents) in files {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }
    let (ok, text, stderr) = quon(dir, &["init", "--dry-run"]);
    assert!(ok, "{stderr}");
    assert!(!dir.join("quon.rs").exists());
    assert!(!dir.join("Cargo.lock").exists());
    assert!(
        !text.contains("default_target") && !text.contains("Qemu::"),
        "{text}"
    );
    assert!(
        text.contains("// q.add(Package::new(\"firmware\")"),
        "{text}"
    );
    let (ok, _, stderr) = quon(dir, &["init"]);
    assert!(ok, "{stderr}");
    let (ok, stdout, stderr) = quon(dir, &["run"]);
    assert!(ok, "{stdout}\n{stderr}");
    assert_eq!(stdout.trim(), "host tool ran");
    let (ok, _, stderr) = quon(dir, &["test"]);
    assert!(ok, "{stderr}");
}
