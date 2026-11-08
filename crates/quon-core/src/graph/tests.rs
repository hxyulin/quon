use super::*;
use quon_config::Build;

fn finish(b: Build) -> BuildGraph {
    b.into_raw()
        .expect("valid graph")
        .graph
        .expect("graph model")
}

#[test]
fn selection_follows_artifacts_and_excludes_unreachable_actions() {
    let mut b = Build::new(".");
    let source = b.add_write("source", "input", b"hello".to_vec());
    let program = b.program("cat");
    let mut run = b.add_run("consumer", &program);
    run.arg_file(&source);
    b.add_run("unreachable", &program);
    let mut inner = b.step("inner");
    inner.depends_on(&run);
    let mut outer = b.step("build");
    outer.depends_on(&inner);
    b.default_step(&outer);
    let graph = finish(b);
    assert_eq!(plan(&graph, None).expect("plan"), [0, 1]);
}

#[test]
fn cycles_and_unknown_steps_report_names() {
    let mut b = Build::new(".");
    let mut a = b.step("a");
    let mut c = b.step("c");
    a.depends_on(&c);
    c.depends_on(&a);
    let graph = finish(b);
    assert!(
        plan(&graph, Some("a"))
            .expect_err("cycle")
            .to_string()
            .contains("cycle at 'a'")
    );
    assert!(
        plan(&graph, Some("missing"))
            .expect_err("missing step")
            .to_string()
            .contains("available steps: a, c")
    );
}

#[test]
fn foreign_handles_and_output_traversal_are_rejected() {
    let mut a = Build::new(".");
    let mut b = Build::new(".");
    let file = a.add_write("a", "a", Vec::new());
    b.step("build").export("foreign", &file);
    assert!(
        b.into_raw()
            .expect_err("foreign handle")
            .to_string()
            .contains("different Build")
    );
    let mut b = Build::new(".");
    b.add_write("escape", "../escape", Vec::new());
    assert!(
        b.into_raw()
            .expect_err("invalid output")
            .to_string()
            .contains("relative path")
    );
}

#[test]
fn duplicate_process_outputs_are_diagnostics_not_borrow_panics() {
    let mut b = Build::new(".");
    let tool = b.program("cat");
    let mut run = b.add_run("generate", &tool);
    run.output_arg("a");
    run.output_arg("a");
    assert!(
        b.into_raw()
            .expect_err("duplicate output")
            .to_string()
            .contains("declared twice")
    );
}

#[test]
#[cfg(unix)]
fn process_freshness_tracks_contents_modes_outputs_and_failure() {
    // Other tests use temp_env to change process-global variables. Hold its
    // lock while asserting reuse of the complete inherited environment.
    temp_env::with_var("QUON_GRAPH_CACHE_TEST", Some("stable"), || {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::write(root.join("input"), "one").expect("input");
        let mut b = Build::new(root);
        let tool = b.program("/bin/sh");
        let input = b.file("input");
        let mut generate = b.add_run("generate", &tool);
        generate.args([
            "-c",
            "printf x >> runs; cat \"$INPUT\" > \"$OUTPUT\"; if test -e fail; then exit 1; fi",
        ]);
        generate.env_file("INPUT", &input);
        let output = generate.output_env("OUTPUT", "generated");
        generate.cacheable();
        b.step("build").export("generated", &output);
        let graph = finish(b);
        let options = Options::default();
        let execute = || super::execute(root, &graph, Some("build"), &options);
        let paths = execute().expect("first build");
        let path = &paths[&(0, "generated".into())];
        assert_eq!(std::fs::read_to_string(path).expect("output"), "one");
        execute().expect("cached build");
        assert_eq!(
            std::fs::read_to_string(root.join("runs")).expect("run count"),
            "x"
        );
        std::fs::write(root.join("input"), "two").expect("changed input");
        execute().expect("changed input rebuild");
        assert_eq!(std::fs::read_to_string(path).expect("output"), "two");
        std::fs::write(path, "tampered").expect("tampered output");
        execute().expect("restore output");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.join("input"), std::fs::Permissions::from_mode(0o700))
                .expect("chmod input");
            execute().expect("permission change rebuild");
        }
        std::fs::write(root.join("fail"), "").expect("failure marker");
        std::fs::write(root.join("input"), "bad").expect("changed input");
        assert!(execute().is_err(), "a failing action must fail the build");
        std::fs::remove_file(root.join("fail")).expect("remove marker");
        execute().expect("retry after failure");
        assert_eq!(std::fs::read_to_string(path).expect("output"), "bad");
    });
}

#[test]
#[cfg(unix)]
fn successful_process_must_produce_every_declared_output() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut b = Build::new(temp.path());
    let tool = b.program("/bin/sh");
    let mut generate = b.add_run("missing", &tool);
    generate.args(["-c", "exit 0"]);
    generate.output_env("OUTPUT", "missing");
    b.step("build").depends_on(&generate);
    let error = execute(temp.path(), &finish(b), Some("build"), &Options::default())
        .expect_err("missing output");
    assert!(error.to_string().contains("without producing"), "{error}");
}

#[test]
fn directory_membership_changes_remove_previous_outputs() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("a"), "A").expect("source");
    let make = |extra: bool| {
        let mut b = Build::new(temp.path());
        let source = b.file("a");
        let mut dir = b.add_directory("tree");
        dir.add_file(&source, "a");
        if extra {
            dir.add_file(&source, "b");
        }
        b.step("build").depends_on(&dir.directory());
        finish(b)
    };
    let first =
        execute(temp.path(), &make(true), Some("build"), &Options::default()).expect("directory");
    assert!(first[&(0, "directory".into())].join("b").exists());
    let second = execute(
        temp.path(),
        &make(false),
        Some("build"),
        &Options::default(),
    )
    .expect("directory after removal");
    assert!(!second[&(0, "directory".into())].join("b").exists());
}

#[test]
#[cfg(unix)]
fn runner_plugins_receive_explicit_files_after_their_producers() {
    struct RecordingRunner(std::sync::Arc<std::sync::Mutex<Option<quon_runner::PrepareRequest>>>);
    impl quon_runner::Runner for RecordingRunner {
        fn validate(
            &self,
            _: &quon_runner::Context,
        ) -> std::result::Result<quon_runner::ValidateResponse, quon_runner::RunnerError> {
            Ok(Default::default())
        }
        fn prepare(
            &self,
            request: &quon_runner::PrepareRequest,
        ) -> std::result::Result<quon_runner::PrepareResponse, quon_runner::RunnerError> {
            *self.0.lock().expect("runner state") = Some(request.clone());
            Ok(quon_runner::PrepareResponse::new(
                "/bin/sh",
                ["-c", "exit 0"],
            ))
        }
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut b = Build::new(temp.path());
    let input = b.add_write("input", "input", b"payload".to_vec());
    let binary = b.program("/bin/sh");
    let mut run = quon_config::graph::runner::run(
        &mut b,
        "custom",
        quon_config::Plugin::new("recording"),
        &binary,
    )
    .expect("runner rule");
    run.setting_file("input/file", &input);
    b.step("run").depends_on(&run);
    let mut options = Options::default();
    options
        .runners
        .register("recording", RecordingRunner(seen.clone()));
    execute(temp.path(), &finish(b), Some("run"), &options).expect("runner invocation");
    let request = seen
        .lock()
        .expect("runner state")
        .clone()
        .expect("runner was invoked");
    let path = request.context.settings["input/file"]
        .as_str()
        .expect("resolved path");
    assert_eq!(std::fs::read(path).expect("producer output"), b"payload");
    assert!(request.context.build_dir.is_dir());
}

#[test]
#[cfg(unix)]
fn cacheable_process_cannot_publish_outputs_when_its_input_changes_during_execution() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("input"), "before").expect("input");
    let mut b = Build::new(temp.path());
    let input = b.file("input");
    let tool = b.program("/bin/sh");
    let mut run = b.add_run("changing-input", &tool);
    run.args([
        "-c",
        "cat \"$INPUT\" > \"$OUTPUT\"; printf after > \"$INPUT\"",
    ]);
    run.env_file("INPUT", &input);
    run.output_env("OUTPUT", "output");
    run.cacheable();
    b.step("build").depends_on(&run);
    let graph = finish(b);
    let error = execute(temp.path(), &graph, Some("build"), &Options::default())
        .expect_err("changing input");
    assert!(error.to_string().contains("inputs changed"), "{error}");
    let directory = action_directory(temp.path(), &graph.actions[0]).expect("action directory");
    assert!(!directory.join("fingerprint.json").exists());
    assert!(!directory.join("out/output").exists());
}
