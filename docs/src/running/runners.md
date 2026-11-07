# Runners

A runner says how Quon starts a built binary. `quon run` starts the
binary `q.run` names with it, and `quon test` runs the integration
tests and boot tests with it. Host tests always run on the host.

Declare a runner with `q.add`, which returns a `Runner` handle, and
name it in the run entry:

```rust,ignore
let qemu = q.add(Qemu::new("qemu-system-x86_64").machine("q35").serial(Serial::Stdio));
q.run(&kernel).runner(&qemu);

// Inherits the `qemu` runner from `dev`.
let dev = q.profile("dev");
q.add(Profile::new("test").inherits(&dev));
```

Every profile uses the run entry's runner unless it, or a profile it
inherits from, names another with `Profile::runner(&r)`. A profile with
no runner can still build, but `quon run` and the integration tests
fail with `profile '<name>' has no runner`. The exception is a
[host profile](../configuration/projects-targets-profiles.md#host-profiles),
which runs its binaries directly when it names no runner.

## A separate test runner

Use `Profile::test_runner(&runner)` when interactive runs and automated
tests need different runners. For example, development can open a QEMU
window and accept a normal close, while tests stay headless and expect
the kernel's debug-exit status:

```rust,ignore
let qemu = Qemu::new("qemu-system-x86_64");
let interactive = q.add(qemu.clone().display(DisplayMode::Default).success_exit_code(0));
let headless = q.add(qemu.display(DisplayMode::None).success_exit_code(33));
q.run(&kernel).runner(&interactive);
q.add(Profile::dev().test_runner(&headless));
```

`quon test` uses the test runner for both integration images and boot
suites. The setting inherits through profiles, and a child can override
it. When no test runner is set, tests use the normal runner. Host tests
continue to execute directly on the host. `quon run -p test` uses that
profile's normal runner; set `.runner(&headless)` on the profile as well
if manual runs should be headless.

## Several run entries

A project with more than one binary to run, such as firmware for
several boards, calls `q.run` once per binary and names each entry:

```rust,ignore
let thumbv7em = Target::builtin("thumbv7em-none-eabihf");
let h723 = q.add(Command::new(["probe-rs", "run", "--chip", "STM32H723VGTx", "{binary}"]));
let f407 = q.add(Command::new(["probe-rs", "run", "--chip", "STM32F407IG", "{binary}"]));
for (entry, package) in [("hero-gimbal", "hero-gimbal-board"), ("sentry-gimbal", "sentry-gimbal-board")] {
    let fw = q.add(Package::new(package).target(&thumbv7em));
    q.run(&fw).name(entry).runner(&h723);
}
let rmc = q.add(Package::new("rm-c-bringup").target(&thumbv7em));
q.run(&rmc).name("bringup-rm-c").runner(&f407);
```

A command works on one entry at a time:

```sh
quon run hero-gimbal         # build the entry, then start it with its runner
quon build hero-gimbal       # build that entry only
quon build                   # build every entry in one schedule
quon test --entry hero-gimbal
```

`quon build`, `quon check` and `quon clippy` with no name take every
entry. `quon run` and `quon configure` with no name need the
project to have one entry. `quon test` with no name runs only the host
tests. `RUN = "<name>"` in [`.quon-config`](../configuration/overrides.md),
or `QUON_RUN`, names the entry a command uses when the command line
names none.

Cargo features resolve per entry, over that entry's package and the
packages no entry owns, as `cargo build -p <package>` resolves them.
Two entries can therefore enable features of one dependency that
exclude each other, such as two chip features of a HAL. A crate that
two entries build with different features builds once for each, and
both builds stay cached.

A feature one entry adds deep in its tree forks every crate above it,
which `quon.rs` does not show. When a build of several entries
compiles a crate more than once for one target, the `Finished` line
says how many, and `quon explain copies` says why, without building:

```text
$ quon explain copies
dm-mc02 0.1.0 (thumbv7em-none-eabihf): 3 copies
  8 entries: engineer-lower, engineer-upper, hero-chassis, …
  3 entries: hku-target-vehicle, sentry-chassis, sentry-gimbal
    devices: features +defmt
    embassy-time: features +defmt, +defmt-timestamp-uptime-us
  1 entry: dm-mc02-bringup
    embassy-time: features +defmt, +defmt-timestamp-uptime-us
```

Each crate lists its copies, the most-used first, with the entries
that use each. Under every other copy are the crates where its
difference starts: a crate whose features differ (`+` only in this
copy, `-` only in the first), or a dependency only one copy has. Rustc
flags never make a copy. Build scripts are left out, since their
copies follow their package's. Crates of two
[named targets](../configuration/projects-targets-profiles.md#flags-for-every-crate-of-a-target)
are not copies of each other.

Building every entry runs one schedule over all of them, so a crate
one board adds compiles alongside another board's. A crate that two
entries build the same way is one job: the first entry's build does
the work, and the other entries find it cached. The `Finished` line
counts each such job once. For 13 firmware boards on two
microcontrollers, a cold build took 21s, where building the boards one
after another with Cargo took 30s.

Each entry builds for its package's target, and the root profiles take
the entry's runner, so a profile's `Profile::runner(&r)` still
overrides it.

Runners have no name in `quon.rs`. Quon names them after their kind
(`qemu`, `qemu-2`, `command`, or the plugin's name), and those names
appear only in messages.

## Kinds

| Kind | Declared with | What it does |
|------|---------------|--------------|
| QEMU | `Qemu::new(program)` | Boots the binary under QEMU. See [QEMU Orchestration](./qemu.md). |
| Command | `Command::new([..])` | Runs the argv, with each `{binary}` replaced by the binary's path. |
| Plugin | `Plugin::new(name)` | Asks the runner plugin `name` for the command. See [Runner plugins](#runner-plugins). |

## Command runners

A command runner covers anything that is not QEMU: flashing a board,
another emulator, or a script of your own.

```rust,ignore
let board = q.add(Command::new(["probe-rs", "run", "--chip", "nRF52840_xxAA", "{binary}"]));

let dev = q.profile("dev");
q.add(Profile::new("hw").inherits(&dev).runner(&board));
```

`quon -p hw run -- --speed 4000` builds the profile and runs
`probe-rs run --chip nRF52840_xxAA <path to the kernel> --speed 4000`.
The arguments after `--` are appended to the argv.

The run passes when the command exits with status 0. A command that
reports success another way can name its own status:

```rust,ignore
let board = q.add(Command::new(["./scripts/run-on-board.sh", "{binary}"]).success_exit_code(33));
```

With `.success_exit_code(n)` set, every other status, 0 included, is a
failure.

`--gdb`, `--uefi`, `--direct` and `--bios` need a runner plugin, such
as QEMU, and fail on a profile that uses a command runner. `--timeout`
applies to every runner.

## Runner plugins

A runner plugin turns a built binary and its settings into the command
Quon starts. Quon keeps the build, the per-test ESP copies, timeouts
and spawning. QEMU is a runner plugin built into the `quon` binary:
`Qemu::new(program)` declares a runner served by the `qemu` plugin, with
the QEMU builder's values as its settings.

Any other plugin is an executable named `quon-runner-<name>` on
`$PATH`. Declare a runner that uses one with `Plugin::new(name)` and set
its settings with `.setting(key, value)`. The value is a string, a
number or a bool, or any JSON value built with
`quon_config::serde_json::json!`.

```rust,ignore
let board = q.add(Plugin::new("probe-rs").setting("chip", "nRF52840_xxAA").setting("speed", 4000));

let dev = q.profile("dev");
q.add(Profile::new("hw").inherits(&dev).runner(&board));
```

To offer a typed builder for a plugin's settings, implement `Declare`;
see [Your own declarations](../configuration/quon-rs.md#your-own-declarations).

`quon -p hw run` then starts `quon-runner-probe-rs` twice:

1. Before the build, with a `validate` request. The plugin checks its
   settings. Its reply says how `quon test` swaps an integration
   test's binary in for the run binary, and may give a default test
   timeout.
2. After the build, with a `prepare` request: the binary's path, the
   paths of the project's ESPs, images and build steps, the arguments
   after `--`, and whether `--gdb` was given. The reply is the program,
   its arguments and environment, the exit status that counts as
   success, and notes for Quon to print before the run.

Each call writes one JSON request to the plugin's stdin and reads one
JSON reply from its stdout. The plugin's stderr goes to the terminal.
`--uefi`, `--direct` and `--bios` reach the plugin as a `boot_mode`
override of its settings.

The `quon-runner` crate has the request and reply types and a
`serve` function that does the reading and writing, so a plugin's
`main` is one line:

```rust,ignore
fn main() -> std::process::ExitCode {
    quon_runner::serve(&MyRunner)
}
```

The `quon-runner-qemu` crate builds the QEMU runner as such an
executable too, and serves as an example of the `Runner` trait.
