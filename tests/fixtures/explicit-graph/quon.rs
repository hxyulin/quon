use quon_config::graph::rust::{self, Rust};
use quon_config::{Build, Profile, Result, Target};

pub fn build(b: &mut Build) -> Result<()> {
    let ws = rust::workspace(b, ".")?;
    let profile = rust::standard_profile(b);
    let tool = rust::build(
        b,
        "tool",
        Rust::new(ws.package("generator")?).profile(Profile::dev()),
    )?;
    let source = b.file("input.txt");
    let mut generate = b.add_run("generate", &tool.bin("generator"));
    generate.arg_file(&source);
    let generated = generate.output_arg("generated.txt");
    let manifest = generate.output_arg("manifest.txt");
    generate.cacheable();

    let spec = Rust::new(ws.package("app")?)
        .target(Target::host())
        .profile(profile)
        .compile_env_file("GENERATED", &generated);
    let app = rust::build(b, "app", spec.clone())?;
    let executable = app.bin("app-tool");
    let mut build = b.step("build");
    build
        .export("app", executable.file())
        .export("manifest", &manifest);
    b.default_step(&build);
    let run = b.add_run("run-app", &executable);
    b.step("run").depends_on(&run);
    let tests = rust::host_tests(b, "tests", spec.clone())?;
    b.step("test").depends_on(&tests);
    let test_check = tests.check(b)?;
    let test_clippy = tests.clippy(b)?;
    b.step("check").depends_on(&test_check);
    b.step("clippy").depends_on(&test_clippy);
    let check = rust::check(b, &app)?;
    let clippy = rust::clippy(b, &app)?;
    b.step("check").depends_on(&check);
    b.step("clippy").depends_on(&clippy);

    for feature in ["left", "right"] {
        let variant = rust::build(b, feature, spec.clone().features([feature]))?;
        b.step("variants").depends_on(&variant.bin("app-tool"));
    }
    let missing = b.program("quon-test-unreachable-program");
    b.add_run("unreachable", &missing);
    Ok(())
}
