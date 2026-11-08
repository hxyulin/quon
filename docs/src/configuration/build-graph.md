# Explicit build graphs

A `quon.rs` can define `pub fn build(b: &mut Build) -> Result<()>` to
construct actions, connect their artifacts and expose named steps. Quon
executes only the actions required by the selected step. The older
`config(&mut Quon)` entrypoint remains supported.

```rust,ignore
use quon_config::graph::rust::{self, Rust};
use quon_config::{Build, Result, Target};

pub fn build(b: &mut Build) -> Result<()> {
    let ws = rust::workspace(b, ".")?;
    let profile = rust::standard_profile(b);
    let app = rust::build(
        b,
        "application",
        Rust::new(ws.package("app")?)
            .target(Target::host())
            .profile(profile),
    )?;
    let executable = app.bin("app");

    let mut build = b.step("build");
    build.export("app", executable.file());
    b.default_step(&build);

    let run = b.add_run("run-app", &executable);
    b.step("run").depends_on(&run);
    Ok(())
}
```

`quon build` executes the declared default step. `quon build <step>`
selects a named step. `quon run` and `quon test` select the `run` and
`test` steps. `quon check` and `quon clippy` select the `check` and
`clippy` steps; the script explicitly adds analysis rules to them.
For graph scripts, `run --dry-run` and `test --dry-run` print the selected
graph rather than a launch command. `--target` does not override explicit
target declarations.
The optional test filter is passed to host tests. Boot and integration
groups are selected through named steps or the corresponding test flags.

## Artifacts and prerequisites

`File`, `Directory` and `Executable` are references to sources or outputs.
They do not require the file to exist during graph construction. Generated
references identify their producing action. Passing one to a consumer
adds the producer dependency automatically.

`arg_file`, `env_file` and `compile_env_file` both supply a path and
declare an input. `input_file` declares a file read implicitly, without
adding an argument. Literal arguments and environment values stay literal.
An executable also carries its compilation target; a cross executable
must be passed to a host tool or runner instead of executed on the host.

Named steps group work. `depends_on` selects another step, action or
generated artifact. `export` names an artifact for inspection and selects
its producer. Ordering dependencies do not replace file input declarations.
Independent actions can execute concurrently, with `-j` limiting graph
workers. Each Rust action uses one backend worker, avoiding nested Cargo
job pools that multiply the requested parallelism.

## Generated files and directories

```rust,ignore
let schema = b.file("schema.idl");
let mut generate = b.add_run("generate", &generator);
generate.arg_file(&schema);
let source = generate.output_arg("generated.rs");
let manifest = generate.output_arg("manifest.json");
generate.cacheable();
```

One process can produce several files, directories or host executables.
`output_arg`, `output_directory_arg`, `output_executable_arg` and
`output_env` declare outputs and supply their paths. Output paths are
relative to the action's output directory and cannot contain `..`.
Successful processes must produce every declared output. Failed processes
discard their outputs and cannot release their dependents.

`add_write` writes literal bytes during execution. `add_directory` maps
files and directory trees into an assembled tree. These operations have no
boot-specific meaning; an ESP layout, asset directory or distribution
bundle uses the same API. `add_download` fetches a SHA-256-pinned input
only when something requires it.

`files_under` enumerates a source directory in sorted order. The script
runs on every invocation, so added and removed files change the graph.
Tracked trees include directory membership, contents and permissions.
Source symlinks require an explicit resolved source. Host programs are
resolved on PATH when required, following package-manager symlinks to
their executable files.

## Freshness

Processes run whenever requested unless marked `cacheable()`. Opting in
means the tool declares everything it reads and produces every output.
This includes additional tools or configuration files that it reads
implicitly. Quon does not sandbox arbitrary processes.

A process cache hit requires matching recipe, tool, inherited environment,
input contents and permissions, and current output digests. Missing or
edited outputs rebuild. Tool outputs use deterministic paths. A failed
execution removes its freshness record before a retry can occur.

Rust actions always consult the existing Cargo or direct backend.
`compile_env_file` includes file contents in the compiler environment
identity, so a build script or proc macro reading that file cannot reuse
stale results merely because its path stayed the same. Graph outputs are
published separately from backend cache paths. Querying a path predicts
where it will be published; it does not establish freshness.

## Rust rules

Each `rust::build` call resolves its selected roots independently.
`ws.packages(...)` explicitly groups roots that should unify features.
Requesting several steps never combines separate feature selections.
Identical resolutions can reuse the same backend directory. Sharing units
between different resolutions is left to a later scheduling improvement.

Target flags apply to the target dependency closure. `root_rustc_flag`
affects the selected package outputs. Profiles supply compiler settings;
runner and test-runner profile settings are rejected by graph Rust rules.
`compile_env` applies to that compilation domain, including dependencies
and build scripts.

`rust::check` and `rust::clippy` add analysis actions from a Rust build's
settings. `rust::host_tests` adds the selected packages' enabled host tests
and doctests, including execution. `RustBuild::integration_tests` returns
explicit `harness = false` executables. The script packages and runs those
executables through ordinary rules.
The host-test suite's `check` and `clippy` methods register analysis of
those same units without executing the tests.

`Build::add_config_source` resolves a `Quon` containing option declarations,
presets and profiles into a generated constants file. It uses the existing
config-file, environment and Kconfig semantics. Pass its output through
`compile_env_file("QUON_CONFIG_RS", ...)` to a build that consumes it.

## Runner rules and composition

`graph::qemu::boot` registers a launch action using the existing QEMU
runner protocol. `Boot::uefi` consumes a specific generated directory.
The executable supplies its target. The rule does not search for a
project-wide ESP or change another build's target.

`graph::runner::run` uses an existing runner plugin with an explicit
executable. Its `setting_file` method supplies tracked artifact paths in
plugin settings. Each runner action has its own scratch directory, so
parallel launches do not share writable firmware or other scratch files.

Project modules can define ordinary Rust functions that register actions
and return structs containing outputs. Pre-build generation and post-build
processing are dependencies between artifacts. Cleanup after failure is a
different lifecycle operation and is not implied by a dependent action.

Importing external rule crates and executing external Rust task
implementations need a separate script-dependency and worker design.
Workspace tools already work as host executables through `rust::build`
and `add_run`.

## Inspection and editor support

`quon explain plan [step]` shows reachable actions, dependencies, selected
profiles and declared compiler flag scopes. It does not execute actions.
`quon configure [step]` writes an analyzer project containing the reachable
Rust builds. It materializes literal generated files, but does not execute
generators, compilation or runners.

Tools can call `Project::load_with_profile`, enumerate `Project::steps`,
and query `Project::output_path` for a named export. These operations do not
execute project actions or connect to hardware. A returned path may be
missing or stale.

See `tests/fixtures/explicit-graph/quon.rs` for a complete generator,
application, host-test and analysis graph.
