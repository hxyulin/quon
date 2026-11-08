//! End-to-end graph construction, generated compiler inputs and feature domains.

mod support;

use std::fs;
use std::path::Path;
use std::process::Output;

fn run(root: &Path, args: &[&str]) -> Output {
    let out = support::quon(root).args(args).output().expect("run quon");
    assert!(
        out.status.success(),
        "{args:?}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
#[ignore = "compiles graph scripts and fixture packages"]
fn graph_builds_generated_inputs_runs_tests_and_keeps_feature_resolutions_separate() {
    let (_temp, root) = support::setup_fixture("explicit-graph");
    let plan = run(&root, &["explain", "plan"]);
    let plan = String::from_utf8_lossy(&plan.stdout);
    assert!(plan.contains("requires generate"), "{plan}");
    assert!(!plan.contains("unreachable"), "{plan}");
    assert!(
        !root.join("build/graph/actions").exists(),
        "planning must not execute actions"
    );
    let project = quon::Project::load(&root).expect("inspect graph");
    let build = project.step("build").expect("build step");
    let predicted = project
        .output_path(build, "app")
        .expect("predict app output");
    assert!(
        !predicted.exists(),
        "querying an export must not build the application"
    );
    let first = run(&root, &["run"]);
    assert_eq!(String::from_utf8_lossy(&first.stdout).trim(), "first");
    assert!(
        predicted.exists(),
        "the build must publish to the predicted path"
    );
    run(&root, &["configure"]);
    let project: serde_json::Value = serde_json::from_slice(
        &fs::read(root.join("rust-project.json")).expect("analyzer project"),
    )
    .expect("valid analyzer JSON");
    assert!(
        project["crates"]
            .as_array()
            .expect("crate array")
            .iter()
            .any(|c| c["root_module"]
                .as_str()
                .is_some_and(|p| p.ends_with("app/src/lib.rs")))
    );
    let cached = run(&root, &["-v", "build"]);
    assert!(
        String::from_utf8_lossy(&cached.stderr).contains("Cached generate"),
        "{}",
        String::from_utf8_lossy(&cached.stderr)
    );
    fs::write(root.join("input.txt"), "second\n").expect("change generator input");
    let changed = run(&root, &["run"]);
    assert_eq!(String::from_utf8_lossy(&changed.stdout).trim(), "second");
    run(&root, &["build", "variants"]);
    let tests = run(&root, &["test"]);
    assert!(String::from_utf8_lossy(&tests.stdout).contains("test result: ok"));
    run(&root, &["check"]);
    run(&root, &["clippy", "--", "-D", "warnings"]);
    // The script protocol must resolve its root independently of the invoking directory.
    let subdirectory = run(&root.join("app/src"), &["run"]);
    assert_eq!(
        String::from_utf8_lossy(&subdirectory.stdout).trim(),
        "second"
    );
    let script = root.join("quon.rs");
    let source = fs::read_to_string(&script).expect("script");
    fs::write(
        &script,
        source.replace(
            "let executable = app.bin(\"app-tool\");",
            "let executable = app.bin(\"absent\");",
        ),
    )
    .expect("invalid binary selection");
    let invalid = support::quon(&root)
        .arg("build")
        .output()
        .expect("invalid build");
    assert!(
        !invalid.status.success(),
        "an unknown exported binary must fail"
    );
    assert!(
        String::from_utf8_lossy(&invalid.stderr).contains("absent"),
        "{}",
        String::from_utf8_lossy(&invalid.stderr)
    );
}
