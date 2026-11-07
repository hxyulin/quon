//! Behavior at the Cargo/Quon boundary. These tests spawn real compilers.
mod support;

use std::fs;
use std::path::Path;

fn write(root: &Path, path: &str, contents: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn run(root: &Path, args: &[&str]) -> (String, String) {
    let output = support::quon(root).args(args).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "quon {args:?}:\n{stdout}\n{stderr}"
    );
    (stdout, stderr)
}

fn project() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['app','helper']\nresolver='2'\n",
    );
    write(
        root.path(),
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={path='../helper'}\n",
    );
    write(
        root.path(),
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        root.path(),
        "helper/src/lib.rs",
        "pub fn value() -> &'static str { env!(\"VALUE\") }\n",
    );
    write(
        root.path(),
        "helper/build.rs",
        "fn main() { println!(\"cargo::rerun-if-changed=value.txt\"); println!(\"cargo::rustc-env=VALUE={}\", std::fs::read_to_string(\"value.txt\").unwrap().trim()); }\n",
    );
    write(root.path(), "helper/value.txt", "first\n");
    write(
        root.path(),
        "app/src/main.rs",
        "fn main() { println!(\"{}\", helper::value()); }\n",
    );
    write(
        root.path(),
        "quon.rs",
        r#"
use quon_config::prelude::*;
pub fn config(q: &mut Quon) -> Result<()> {
    q.project("cargo-backend", "0.1.0");
    q.cargo_workspace(".");
    let app = q.add(Package::new("app"));
    q.run(&app);
    Ok(())
}
"#,
    );
    root
}

#[test]
#[ignore]
fn configuration_source_is_tracked_by_cargo_and_direct_builds() {
    let root = project();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['app','helper','settings']\nresolver='2'\n",
    );
    write(
        root.path(),
        "settings/Cargo.toml",
        "[package]\nname='settings'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        root.path(),
        "settings/src/lib.rs",
        "#![no_std]\ninclude!(env!(\"QUON_CONFIG_RS\"));\n",
    );
    write(
        root.path(),
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nsettings={path='../settings'}\n",
    );
    write(
        root.path(),
        "app/src/lib.rs",
        "pub fn enabled() -> bool { settings::ENABLED }\n",
    );
    write(
        root.path(),
        "app/src/main.rs",
        "fn main() { println!(\"{}\", app::enabled()); }\n",
    );
    let config = r#"
use quon_config::prelude::*;
pub fn config(q: &mut Quon) -> Result<()> {
    q.project("config-source", "0.1.0");
    q.cargo_workspace(".").config_source();
    let enabled = q.add(opt::bool("ENABLED"));
    let preset = q.add(Preset::new("enabled").set(&enabled, true));
    let dev = q.profile("dev");
    q.add(Profile::new("enabled").inherits(&dev).preset(&preset));
    let app = q.add(Package::new("app"));
    q.run(&app);
    Ok(())
}
"#;
    write(root.path(), "quon.rs", config);
    let binary = || {
        let model = quon_core::load_build_model(root.path()).unwrap();
        let resolved = quon_core::resolve_config(&model, "dev", None, root.path(), None).unwrap();
        let ctx = quon_core::CompileCtx::new(
            quon_core::BuildLayout::new(root.path().join("build"), "config-source"),
            std::sync::Arc::new(quon_core::RustcInfo::probe().unwrap()),
        );
        quon_core::crate_outputs(&ctx, &model, &resolved).unwrap()
            [&model.crates.lookup("app").unwrap()]
            .clone()
    };
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "false", "{stderr}");
    let cargo_false = binary();
    let sources = root
        .path()
        .join("build/generated/config-source_config/source");
    let source = fs::read_dir(&sources)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            fs::read_to_string(p)
                .unwrap()
                .contains("ENABLED: bool = false")
        })
        .unwrap();
    fs::write(&source, "compile_error!(\"corrupted generated source\");").unwrap();
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "false", "{stderr}");
    fs::remove_file(source).unwrap();
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "false", "{stderr}");
    assert!(stderr.contains("Cargo host"), "{stderr}");
    run(root.path(), &["configure"]);
    let analysis: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("rust-project.json")).unwrap()).unwrap();
    let settings = analysis["crates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["root_module"]
                .as_str()
                .is_some_and(|s| s.ends_with("settings/src/lib.rs"))
        })
        .unwrap();
    let source = Path::new(settings["env"]["QUON_CONFIG_RS"].as_str().unwrap());
    assert!(
        fs::read_to_string(source)
            .unwrap()
            .contains("ENABLED: bool = false")
    );
    let (_, unchanged) = run(root.path(), &["build"]);
    assert_eq!(support::summary(&unchanged).0, 0, "{unchanged}");
    let (stdout, stderr) = run(root.path(), &["run", "-p", "enabled"]);
    assert_eq!(stdout.trim(), "true", "{stderr}");
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "false", "{stderr}");
    let override_file = root.path().join("enabled.config");
    fs::write(&override_file, "ENABLED = true\n").unwrap();
    let (stdout, stderr) = run(root.path(), &["run", "-C", override_file.to_str().unwrap()]);
    assert_eq!(stdout.trim(), "true", "{stderr}");
    let previous = std::process::Command::new(cargo_false).output().unwrap();
    assert!(previous.status.success());
    assert_eq!(
        String::from_utf8_lossy(&previous.stdout).trim(),
        "false",
        "configurations of the same profile must keep separate published outputs"
    );
    // A library-specific flag retains the direct backend, including the
    // same Cargo dependency on the generated configuration source.
    write(
        root.path(),
        "quon.rs",
        &config.replace(
            "Package::new(\"app\")",
            "Package::new(\"app\").cfg(\"direct\")",
        ),
    );
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "false", "{stderr}");
    let direct_false = binary();
    let (stdout, stderr) = run(root.path(), &["run", "-p", "enabled"]);
    assert_eq!(stdout.trim(), "true", "{stderr}");
    run(root.path(), &["run", "-C", override_file.to_str().unwrap()]);
    let previous = std::process::Command::new(direct_false).output().unwrap();
    assert!(previous.status.success());
    assert_eq!(String::from_utf8_lossy(&previous.stdout).trim(), "false");
}

#[test]
#[ignore]
fn cargo_compiles_runner_integration_images_only_when_requested() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['kernel']\nresolver='2'\n",
    );
    write(
        root.path(),
        "kernel/Cargo.toml",
        "[package]\nname='kernel'\nversion='0.1.0'\nedition='2024'\n[lib]\ntest=false\ndoctest=false\n[[bin]]\nname='kernel'\npath='src/main.rs'\ntest=false\n[[test]]\nname='heap'\nharness=false\n",
    );
    write(
        root.path(),
        "kernel/src/lib.rs",
        "#![no_std]\npub fn value() -> u32 { 42 }\n",
    );
    let image = r#"#![no_std]
#![no_main]
#[unsafe(no_mangle)] pub extern "C" fn _start() -> ! {
    core::hint::black_box(kernel::value());
    loop { core::hint::spin_loop(); }
}
#[panic_handler] fn panic(_: &core::panic::PanicInfo) -> ! { loop { core::hint::spin_loop(); } }
"#;
    write(root.path(), "kernel/src/main.rs", image);
    write(
        root.path(),
        "kernel/tests/heap.rs",
        "compile_error!(\"test image must not build normally\");",
    );
    let script = "ENTRY(_start)\nSECTIONS { . = 0x100000; .text : { *(.text .text.*) } .rodata : { *(.rodata .rodata.*) } .data : { *(.data .data.*) } .bss : { *(.bss .bss.*) } }\n";
    write(root.path(), "kernel.ld", script);
    write(
        root.path(),
        "kernel/build.rs",
        r#"fn main() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../kernel.ld");
    println!("cargo::rerun-if-changed={}", script.display());
    println!("cargo::rustc-link-arg-bin=kernel=-T{}", script.display());
    println!("cargo::rustc-link-arg-tests=-T{}", script.display());
}"#,
    );
    write(
        root.path(),
        "quon.rs",
        r#"
use quon_config::prelude::*;
pub fn config(q: &mut Quon) -> Result<()> {
    q.project("cargo-images", "0.1.0");
    q.cargo_workspace(".");
    let target = Target::builtin("x86_64-unknown-none").named("kernel").rustc_flag("-Crelocation-model=static");
    q.default_target(&target);
    let kernel = q.add(Package::new("kernel"));
    let runner = q.add(Command::new(["true"]));
    q.run(&kernel).runner(&runner);
    Ok(())
}
"#,
    );
    let model = quon_core::load_build_model(root.path()).unwrap();
    assert_eq!(model.cargo_builds.len(), 1, "{:?}", model.direct_builds);
    assert!(model.cargo_builds[0].outputs.iter().any(
        |o| matches!(&o.selector, quon_core::model::CargoTarget::Test(name) if name == "heap")
    ));
    run(root.path(), &["build"]);
    let failed = support::quon(root.path())
        .args(["test", "--integration"])
        .output()
        .unwrap();
    assert!(!failed.status.success(), "the test image must be compiled");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("test image must not build normally"));
    write(
        root.path(),
        "kernel/tests/heap.rs",
        &format!("{image}\n#[cfg(not(test))] compile_error!(\"test cfg is missing\");\n"),
    );
    let (_, stderr) = run(root.path(), &["test", "--integration"]);
    assert!(stderr.contains("integration 1 of 1"), "{stderr}");
    run(root.path(), &["check"]);
    run(root.path(), &["clippy", "--", "-D", "warnings"]);
    // Quon-only link arguments cannot reach Cargo's implicit kernel bin.
    let config = fs::read_to_string(root.path().join("quon.rs")).unwrap();
    write(
        root.path(),
        "quon.rs",
        &config.replace(
            "Package::new(\"kernel\")",
            "Package::new(\"kernel\").linker_script(\"kernel.ld\")",
        ),
    );
    let direct = quon_core::load_build_model(root.path()).unwrap();
    assert!(direct.cargo_builds.is_empty(), "{:?}", direct.direct_builds);
    assert!(
        direct
            .direct_builds
            .values()
            .any(|r| r.contains("implicit binaries"))
    );
}

#[test]
#[ignore]
fn disabled_doctests_preserve_the_host_feature_domain() {
    let root = project();
    write(
        root.path(),
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[lib]\ndoctest=false\n[dependencies]\nhelper={path='../helper'}\n[features]\ndefault=['helper/extra']\n",
    );
    write(
        root.path(),
        "app/src/lib.rs",
        "/// ```\n/// compile_error!(\"disabled doctest ran\");\n/// ```\npub fn app() {}\n#[test] fn unit_test_runs() {}\n",
    );
    write(
        root.path(),
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n[features]\nextra=[]\n",
    );
    write(
        root.path(),
        "helper/src/lib.rs",
        "/// ```\n/// assert!(helper::EXTRA);\n/// ```\npub const EXTRA: bool=cfg!(feature=\"extra\");\npub fn value() -> &'static str { \"first\" }\n#[test] fn feature_from_other_root_is_enabled() { assert!(EXTRA); }\n",
    );
    let config = fs::read_to_string(root.path().join("quon.rs"))
        .unwrap()
        .replace(
            "    q.run(&app);",
            "    q.run(&app);\n    q.host_tests().packages([\"app\", \"helper\"]);",
        );
    write(root.path(), "quon.rs", &config);
    let (stdout, stderr) = run(root.path(), &["test", "--host"]);
    assert!(
        stdout.contains("test unit_test_runs ... ok"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("test feature_from_other_root_is_enabled ... ok"),
        "{stdout}\n{stderr}"
    );
    assert!(stderr.contains("helper (doctests)"), "{stderr}");
    assert!(!stderr.contains("app (doctests)"), "{stderr}");
}

#[test]
#[ignore]
fn cargo_owns_freshness_and_publishes_predictable_outputs() {
    let root = project();
    let (stdout, first) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "first", "{first}");
    assert!(first.contains("Cargo host"), "{first}");
    let model = quon_core::load_build_model(root.path()).unwrap();
    assert_eq!(model.cargo_builds.len(), 1);
    assert_eq!(
        model.crates.len(),
        1,
        "Cargo's dependencies must not be expanded into Quon units"
    );
    let resolved = quon_core::resolve_config(&model, "dev", None, root.path(), None).unwrap();
    let ctx = quon_core::CompileCtx::new(
        quon_core::BuildLayout::new(root.path().join("build"), "cargo-backend"),
        std::sync::Arc::new(quon_core::RustcInfo::probe().unwrap()),
    );
    let units = quon_core::unit::lower(&model, &resolved, &Default::default()).unwrap();
    let dag = quon_core::build_dag(&resolved, &model, &units).unwrap();
    assert_eq!(
        dag.nodes,
        [quon_core::scheduler::DagNode::Cargo(0)],
        "Cargo outputs need no forwarding compile jobs"
    );
    let outputs = quon_core::crate_outputs(&ctx, &model, &resolved).unwrap();
    let binary = outputs.values().next().unwrap();
    assert!(binary.is_file(), "predicted output {binary:?}");
    let (_, second) = run(root.path(), &["build"]);
    assert_eq!(support::summary(&second), (0, 1), "{second}");
    fs::write(binary, "corrupted published copy").unwrap();
    let (stdout, restored) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "first", "{restored}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(binary, fs::Permissions::from_mode(0o644)).unwrap();
        let (stdout, restored) = run(root.path(), &["run"]);
        assert_eq!(
            stdout.trim(),
            "first",
            "executable permissions must be restored: {restored}"
        );
    }
    write(root.path(), "helper/value.txt", "second\n");
    let (stdout, rebuilt) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "second", "{rebuilt}");
    assert_eq!(support::summary(&rebuilt).0, 1, "{rebuilt}");
    run(root.path(), &["check"]);
    run(root.path(), &["clippy", "--", "-D", "warnings"]);
    run(root.path(), &["configure"]);
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("rust-project.json")).unwrap()).unwrap();
    let helper = json["crates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| {
            c["root_module"]
                .as_str()
                .is_some_and(|s| s.ends_with("helper/src/lib.rs"))
        })
        .unwrap();
    assert!(
        helper["env"]["OUT_DIR"]
            .as_str()
            .is_some_and(|p| Path::new(p).is_dir()),
        "{helper:#}"
    );
    assert_eq!(helper["env"]["VALUE"], "second", "{helper:#}");
    write(
        root.path(),
        "helper/src/lib.rs",
        "compile_error!(\"cargo failure must propagate\");\n",
    );
    let failed = support::quon(root.path()).arg("run").output().unwrap();
    assert!(!failed.status.success());
    let error = String::from_utf8_lossy(&failed.stderr);
    assert!(error.contains("cargo failure must propagate"), "{error}");
    assert!(!String::from_utf8_lossy(&failed.stdout).contains("second"));
}

#[test]
#[ignore]
fn configuration_injection_keeps_the_target_domain_direct() {
    let root = project();
    let config = fs::read_to_string(root.path().join("quon.rs"))
        .unwrap()
        .replace(
            "Package::new(\"app\")",
            "Package::new(\"app\").link_config().target(&Target::builtin(\"x86_64-unknown-none\"))",
        );
    write(root.path(), "quon.rs", &config);
    let model = quon_core::load_build_model(root.path()).unwrap();
    assert!(model.cargo_builds.is_empty());
    assert!(
        model
            .direct_builds
            .values()
            .any(|r| r.contains("generated configuration")),
        "{:?}",
        model.direct_builds
    );
}

#[test]
#[ignore]
fn equal_triples_keep_cpu_flags_features_and_linker_inputs_separate() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "Cargo.toml",
        "[workspace]\nmembers=['a','b','helper']\nresolver='2'\n",
    );
    write(
        root.path(),
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='0.1.0'\nedition='2024'\n[features]\na=[]\nb=[]\n",
    );
    write(
        root.path(),
        "helper/src/lib.rs",
        r#"#![no_std]
#[cfg(all(feature="a", feature="b"))]
compile_error!("chip features leaked between entries");
#[cfg(feature="a")] pub const CHIP: u8 = 1;
#[cfg(feature="b")] pub const CHIP: u8 = 2;
"#,
    );
    write(
        root.path(),
        "helper/build.rs",
        r#"fn main() {
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").unwrap();
    let chip = if std::env::var_os("CARGO_FEATURE_A").is_some() { "x86-64-v2" } else { "x86-64-v3" };
    assert!(flags.contains(chip), "wrong target flags: {flags}");
    println!("cargo::rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
}"#,
    );
    for name in ["a", "b"] {
        write(
            root.path(),
            &format!("{name}/Cargo.toml"),
            &format!(
                "[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nhelper={{path='../helper',features=['{name}']}}\n"
            ),
        );
        write(
            root.path(),
            &format!("{name}/src/main.rs"),
            r#"#![no_std]
#![no_main]
#[unsafe(no_mangle)] pub extern "C" fn _start() -> ! {
    core::hint::black_box(helper::CHIP);
    loop { core::hint::spin_loop(); }
}
#[panic_handler] fn panic(_: &core::panic::PanicInfo) -> ! { loop { core::hint::spin_loop(); } }
"#,
        );
    }
    let script = "ENTRY(_start)\nSECTIONS { . = 0x100000; .text : { *(.text .text.*) } .rodata : { *(.rodata .rodata.*) } .data : { *(.data .data.*) } .bss : { *(.bss .bss.*) } }\n";
    write(root.path(), "kernel.ld", script);
    write(
        root.path(),
        "quon.rs",
        r#"
use quon_config::prelude::*;
pub fn config(q: &mut Quon) -> Result<()> {
    q.project("cargo-cpus", "0.1.0");
    q.cargo_workspace(".");
    let cpu_a = Target::builtin("x86_64-unknown-none").named("cpu-a").rustc_flag("-Ctarget-cpu=x86-64-v2");
    let cpu_b = Target::builtin("x86_64-unknown-none").named("cpu-b").rustc_flag("-Ctarget-cpu=x86-64-v3");
    let a = q.add(Package::new("a").target(&cpu_a).linker_script("kernel.ld"));
    let b = q.add(Package::new("b").target(&cpu_b).linker_script("kernel.ld"));
    q.run(&a).name("a");
    q.run(&b).name("b");
    Ok(())
}
"#,
    );
    let (_, first) = run(root.path(), &["build"]);
    assert!(
        first.contains("Cargo cpu-a") && first.contains("Cargo cpu-b"),
        "{first}"
    );
    let a = root.path().join("build/cross/cpu-a/dev/final/a");
    let b = root.path().join("build/cross/cpu-b/dev/final/b");
    assert!(a.is_file() && b.is_file(), "{first}");
    let before = fs::read(&a).unwrap();
    let (_, second) = run(root.path(), &["build"]);
    assert_eq!(support::summary(&second), (0, 2), "{second}");
    write(
        root.path(),
        "kernel.ld",
        &script.replace("0x100000", "0x200000"),
    );
    let (_, third) = run(root.path(), &["build"]);
    assert_eq!(
        support::summary(&third).0,
        2,
        "editing the linker script must relink both outputs: {third}"
    );
    assert_ne!(fs::read(&a).unwrap(), before);
    run(root.path(), &["check"]);
    run(root.path(), &["clippy"]);
}

#[test]
#[ignore]
fn equally_named_tests_in_different_packages_both_run() {
    let root = project();
    write(
        root.path(),
        "app/src/lib.rs",
        "/// ```\n/// assert_eq!(1 + 1, 2);\n/// ```\npub fn library() {}\n",
    );
    for package in ["app", "helper"] {
        let manifest = root.path().join(package).join("Cargo.toml");
        let text = fs::read_to_string(&manifest).unwrap();
        fs::write(manifest, format!("{text}\n[features]\ndefault=[]\n")).unwrap();
    }
    for package in ["app", "helper"] {
        write(
            root.path(),
            &format!("{package}/tests/protocol.rs"),
            &format!(
                "#[test] fn {package}_protocol() {{ assert_eq!(env!(\"CARGO_PKG_NAME\"), \"{package}\"); }}\n"
            ),
        );
    }
    let config = fs::read_to_string(root.path().join("quon.rs"))
        .unwrap()
        .replace(
            "    q.run(&app);",
            "    q.run(&app);\n    q.host_tests().packages([\"app\", \"helper\"]);",
        );
    write(root.path(), "quon.rs", &config);
    let (stdout, stderr) = run(root.path(), &["test"]);
    assert!(
        stdout.contains("test app_protocol ... ok"),
        "{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("test helper_protocol ... ok"),
        "{stdout}\n{stderr}"
    );
    assert!(stderr.contains("passed: host 6 of 6"), "{stderr}");
}

#[test]
#[ignore]
fn workspace_profiles_supply_defaults_and_quon_overrides_them() {
    let root = project();
    let manifest = root.path().join("Cargo.toml");
    let original = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, format!("{original}\n[profile.dev]\nopt-level=1\ndebug=false\ndebug-assertions=false\noverflow-checks=false\n[profile.release]\nopt-level='s'\ndebug=true\nlto='thin'\n")).unwrap();
    write(
        root.path(),
        "app/src/main.rs",
        "fn main() { println!(\"{}\", cfg!(debug_assertions)); }\n",
    );
    let model = quon_core::load_build_model(root.path()).unwrap();
    let dev = quon_core::resolve_config(&model, "dev", None, root.path(), None)
        .unwrap()
        .profile;
    assert_eq!(dev.opt_level.as_str(), "1");
    assert!(!dev.debug_info && !dev.debug_assertions && !dev.overflow_checks);
    let release = quon_core::resolve_config(&model, "release", None, root.path(), None)
        .unwrap()
        .profile;
    assert_eq!(release.opt_level.as_str(), "s");
    assert!(release.debug_info);
    assert_eq!(release.lto.as_deref(), Some("thin"));
    let (stdout, stderr) = run(root.path(), &["run", "-v"]);
    assert_eq!(stdout.trim(), "false", "{stderr}");
    assert!(!stderr.contains("profile.quon.opt-level=0"), "{stderr}");
    let config = fs::read_to_string(root.path().join("quon.rs")).unwrap();
    write(
        root.path(),
        "quon.rs",
        &config.replace(
            "    q.run(&app);",
            "    q.run(&app);\n    q.add(Profile::dev().opt_level(2).debug_assertions(true));",
        ),
    );
    let (stdout, stderr) = run(root.path(), &["run", "-v"]);
    assert_eq!(stdout.trim(), "true", "{stderr}");
    assert!(stderr.contains("profile.quon.opt-level=2"), "{stderr}");
    // A final library cfg makes this domain use direct compilation.
    write(
        root.path(),
        "quon.rs",
        &config
            .replace(
                "Package::new(\"app\")",
                "Package::new(\"helper\").cfg(\"direct\")",
            )
            .replace("    q.run(&app);", "    let _ = app;"),
    );
    let direct = quon_core::load_build_model(root.path()).unwrap();
    assert!(direct.cargo_builds.is_empty());
    let dev = quon_core::resolve_config(&direct, "dev", None, root.path(), None)
        .unwrap()
        .profile;
    assert_eq!(dev.opt_level.as_str(), "1");
    assert!(!dev.debug_assertions);
    run(root.path(), &["build"]);
}

#[test]
#[ignore]
fn host_dependencies_build_from_source_pins_and_track_transitive_edits() {
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "quon.rs",
        r#"
use quon_config::prelude::*;
pub fn config(q: &mut Quon) -> Result<()> {
    q.project("host-deps", "0.1.0");
    let dep = q.add(Dependency::path("wrapper", "wrapper"));
    let middle = q.add(Crate::lib("middle", "middle").dep(&dep));
    let app = q.add(Crate::bin("app", "app").dep(&middle));
    q.run(&app);
    Ok(())
}
"#,
    );
    write(
        root.path(),
        "wrapper/Cargo.toml",
        "[package]\nname='wrapper'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nleaf={path='../leaf'}\n",
    );
    // Vendoring must not compile a dependency, even if its source is broken.
    write(
        root.path(),
        "wrapper/src/lib.rs",
        "compile_error!(\"not ready\");\n",
    );
    write(
        root.path(),
        "leaf/Cargo.toml",
        "[package]\nname='leaf'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        root.path(),
        "leaf/src/lib.rs",
        "pub fn value() -> u32 { 7 }\n",
    );
    write(
        root.path(),
        "middle/src/lib.rs",
        "pub fn value() -> u32 { wrapper::value() }\n",
    );
    write(
        root.path(),
        "app/src/main.rs",
        "fn main() { println!(\"{}\", middle::value()); }\n",
    );
    run(root.path(), &["vendor"]);
    let lock = fs::read_to_string(root.path().join("quon.lock")).unwrap();
    assert!(
        !lock.contains("artifact_path") && !lock.contains("search_dirs"),
        "{lock}"
    );
    assert!(
        !lock.contains(root.path().to_str().unwrap()),
        "source pins must be portable: {lock}"
    );
    let failed = support::quon(root.path()).arg("build").output().unwrap();
    assert!(!failed.status.success(), "compilation belongs to build");
    assert!(String::from_utf8_lossy(&failed.stderr).contains("not ready"));
    write(
        root.path(),
        "wrapper/src/lib.rs",
        "pub fn value() -> u32 { leaf::value() }\n",
    );
    // A cold build must recreate the generated workspace from source pins.
    fs::remove_dir_all(root.path().join("build")).unwrap();
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "7", "{stderr}");
    let (_, second) = run(root.path(), &["build"]);
    assert_eq!(support::summary(&second).0, 0, "{second}");
    write(
        root.path(),
        "leaf/src/lib.rs",
        "pub fn value() -> u32 { 9 }\n",
    );
    let (stdout, stderr) = run(root.path(), &["run"]);
    assert_eq!(stdout.trim(), "9", "{stderr}");
    assert_eq!(
        fs::read_to_string(root.path().join("quon.lock")).unwrap(),
        lock
    );
    run(root.path(), &["check"]);
    run(root.path(), &["clippy", "--", "-D", "warnings"]);
}

#[test]
#[ignore]
fn vendored_git_sources_build_without_the_repository_or_cargo_cache() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("upstream");
    write(
        &repo,
        "Cargo.toml",
        "[package]\nname='git-helper'\nversion='0.1.0'\nedition='2024'\n",
    );
    write(
        &repo,
        "src/lib.rs",
        "include!(concat!(env!(\"OUT_DIR\"), \"/value.rs\"));\n",
    );
    write(
        &repo,
        "build.rs",
        r#"fn main() {
        std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("value.rs"), "pub fn value() -> u32 { 23 }").unwrap();
    }"#,
    );
    for args in [
        vec!["init"],
        vec!["add", "."],
        vec![
            "-c",
            "user.name=Quon test",
            "-c",
            "user.email=quon-test@example.invalid",
            "commit",
            "-m",
            "source fixture",
        ],
    ] {
        let output = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let project = root.path().join("project");
    write(
        &project,
        "quon.rs",
        &format!(
            r#"
use quon_config::prelude::*;
pub fn config(q: &mut Quon) -> Result<()> {{
    q.project("git-deps", "0.1.0");
    let dep = q.add(Dependency::git("git-helper", "file://{}"));
    let app = q.add(Crate::bin("app", "app").dep(&dep));
    q.run(&app);
    Ok(())
}}
"#,
            repo.display()
        ),
    );
    write(
        &project,
        "app/src/main.rs",
        "fn main() { println!(\"{}\", git_helper::value()); }\n",
    );
    run(&project, &["vendor"]);
    fs::remove_dir_all(project.join("build")).unwrap();
    fs::rename(&repo, root.path().join("upstream-unavailable")).unwrap();
    let empty_cargo_home = root.path().join("empty-cargo-home");
    fs::create_dir(&empty_cargo_home).unwrap();
    let output = support::quon(&project)
        .arg("run")
        .env("CARGO_HOME", &empty_cargo_home)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "23");
}
