# Commands and flags

Complete CLI reference for Quon.

## Global flags

These flags apply to all commands.

| Flag | Short | Description |
|------|-------|-------------|
| `--profile <NAME>` | `-p` | Profile to use (overrides default) |
| `--release` | `-r` | Use the `release` profile; same as `-p release` |
| `--target <NAME>` | `-t` | Declared Quon target name (overrides the profile's primary target) |
| `--config-file <PATH>` | `-C` | Override file path (default: `.quon-config`) |
| `--jobs <N>` | `-j` | Parallel compile jobs (default: host parallelism) |
| `--verbose` | `-v` | Show freshness decisions, direct-backend reasons, Cargo invocations and failed direct rustc commands |
| `--quiet` | `-q` | Print only warnings and errors |
| `--color <WHEN>` | | `auto` (default), `always` or `never`. `auto` colors when stderr is a terminal and `NO_COLOR` is unset |

## Commands

### `quon init`

Write a `quon.rs` for the Cargo workspace in the current directory. Quon
uses Cargo metadata without resolving dependencies. `--target` or a single
Cargo `build.target` selects a target; installed toolchain targets remain
hints. Identifiable host tools keep host targets, and uncertain firmware
assignments become TODOs. Boot templates require a bootloader request.
See [Generating quon.rs](../getting-started/init.md).

| Flag | Description |
|------|-------------|
| `--target <TRIPLE>` | Target triple or `.json` spec; repeatable. Overrides inference. |
| `--kernel <PACKAGE>` | Explicitly select the program package; a targetless firmware selection remains a TODO. |
| `--bootloader limine\|uefi\|none` | How `quon run` boots the kernel. Default: `none`. |
| `--limine <VERSION>` | Pin a Limine release with an empty hash; the first build prints the hash. |
| `--force` | Overwrite an existing `quon.rs`. |
| `--dry-run` | Print the file instead of writing it. |

```sh
quon init
quon init --target x86_64-unknown-none --bootloader limine --limine 11.4.1
```

### `quon build [ENTRY]`

Build the project. Compiles all crates in the build model using the resolved
profile. With several [run entries](../running/runners.md#several-run-entries),
`ENTRY` builds one; without it, `RUN` in `.quon-config` names one, else
every entry participates in one schedule. Compatible domains compile
through Cargo; the rest use direct rustc compilation. Builtin targets use
prebuilt libraries unless `.build_std()` requests a custom sysroot.
Normal builds skip test-only targets. See [Backend selection](../build-system/how-it-works.md#backend-selection).

```sh
quon build
quon build -p release
quon build -t aarch64-unknown-none
quon build hero-gimbal
```

### `quon check [ENTRY]`

Run a metadata-only check pass over every crate. `ENTRY` works as for
`quon build`. Equivalent to `cargo check`
with the project's selected Cargo or direct backend and compiler settings.
It includes test targets and skips final linking, build steps, ESPs and
images. Direct check outputs go to `build/tool/check/`; Cargo manages its
own check artifacts under `build/cargo/`.

```sh
quon check
```

### `quon clippy [ENTRY] [-- ARGS]`

Run Clippy over the selected build and test targets. `ENTRY` works as for
`quon build`. Compatible domains use Cargo's Clippy integration. Direct
compilation uses `clippy-driver`, resolved in the following
order:

1. The `$CLIPPY_DRIVER` environment variable
2. A `clippy-driver` binary next to the active `rustc`
3. `clippy-driver` on `$PATH`

Direct output goes to `build/tool/clippy/`; Cargo keeps its internal
artifacts under `build/cargo/`. Arguments after `--` go to
clippy for every linted crate, as with `cargo clippy`. Vendored crates
still have their lints capped. The arguments are part of each crate's
cache key, so a crate that linted with only warnings lints again once
they are denied.

```sh
quon clippy
quon clippy -- -D warnings
```

### `quon fmt [--check]`

Run `rustfmt` over the project's own crates: those declared in
`quon.rs` and the members of the Cargo workspace. Registry and
out-of-tree path dependencies are left alone, as under `cargo fmt`.

| Flag | Description |
|------|-------------|
| `--check` | Verify formatting without rewriting files. Exits non-zero if any file is unformatted. |

```sh
quon fmt
quon fmt --check
```

### `quon clean [--keep-sysroot]`

Remove the `build/` directory.

| Flag | Description |
|------|-------------|
| `--keep-sysroot` | Preserve the sysroot directory, avoiding expensive recompilation of `core`, `alloc`, and `compiler_builtins` on the next build. |

```sh
quon clean
quon clean --keep-sysroot
```

### `quon configure [ENTRY] [--output PATH]`

Generate a `rust-project.json` file combining Cargo manifests with Quon's
targets, configuration and generated artifacts. With
several run entries, `ENTRY` (or `RUN` in `.quon-config`) names the one
whose crates and features the editor sees.

| Flag | Short | Description |
|------|-------|-------------|
| `--output` | `-o` | Output path (default: `<project_root>/rust-project.json`) |

```sh
quon configure
quon configure -o ./ide/rust-project.json
```

See [rust-analyzer](../tooling/rust-analyzer.md) for details on editor
integration.

### `quon setup`

Build the quon-config library that `quon.rs` links against, for the
rustc the current directory uses, and print the library's directory.
The library is built from the sources embedded in `quon`, once per
Quon version and rustc, into
`$QUON_HOME` (default `~/.quon`) and shared by every project. Other
commands build it on first use, so `setup` is only needed to do that
ahead of time, for example before going offline. See
[the quon-config library](../configuration/quon-rs.md#the-quon-config-library-and-quon).

```sh
quon setup
```

### `quon vendor [--check] [--force] [--offline]`

Vendor external dependencies into the project.

This prepares sources and portable lock data; it does not compile Rust.
Explicit host `Dependency` items compile through Cargo during a later build.
Workspace `.vendored(...)` selects editable sources and direct compilation.

| Flag | Description |
|------|-------------|
| `--check` | Verify vendor tree integrity without modifying anything. Exits non-zero if the vendor directory has drifted from the lockfile. |
| `--force` | Re-run `cargo vendor` unconditionally, even if the vendor directory appears fresh. |
| `--offline` | No network access. The lockfile must already exist. |

```sh
quon vendor
quon vendor --check
quon vendor --force
```

### `quon run [flags] [ENTRY] [-- RUNNER_ARGS...]`

Build the project and start the profile's run binary with its
[runner](../running/runners.md). With several
[run entries](../running/runners.md#several-run-entries), `ENTRY` (or
`RUN` in `.quon-config`) names the one to start. Arguments after `--`
are appended to the runner's: QEMU's, or a command runner's argv. `--gdb`, `--uefi`,
`--direct` and `--bios` need a QEMU runner.

| Flag | Short | Description |
|------|-------|-------------|
| `--uefi` | | Force UEFI boot (conflicts with `--direct`) |
| `--direct` | | Force direct kernel boot (conflicts with `--uefi`) |
| `--bios` | | Force BIOS boot from the configured disk; conflicts with `--uefi` and `--direct` |
| `--timeout <SECS>` | `-T` | Kill the runner after N seconds |
| `--dry-run` | | Print the runner command without building or starting it |
| `--no-build` | | Skip the build step (use existing artifacts) |
| `--gdb` | | Start with a GDB server, halting at the first instruction |

```sh
quon run
quon run -p release
quon run --uefi --timeout 30
quon run --gdb -- -d int
quon run --dry-run
quon run hero-gimbal -- --speed 4000
```

### `quon test [flags] [FILTER] [-- RUNNER_ARGS...]`

Build the active profile with its tests, then run the host tests, the
integration tests and the boot tests, in that order. A failed run does
not stop the others; the command fails at the end if any run failed.
`FILTER` goes to each host test executable as libtest's filter, and
selects integration and boot tests by name. See
[Testing](../running/testing.md).

| Flag | Short | Description |
|------|-------|-------------|
| `--entry <NAME>` | `-e` | The run entry whose integration and boot tests run. With several entries and none named, only the host tests run |
| `--host` | | Run the host tests |
| `--integration` | | Run the integration tests |
| `--boot` | | Run the boot tests |
| `--uefi` | | Force UEFI boot (conflicts with `--direct`) |
| `--direct` | | Force direct kernel boot |
| `--timeout <SECS>` | `-T` | Per-test runner timeout; defaults to the profile's timeout, then the runner's, then 60 seconds |
| `--dry-run` | | Print each test's command without building or running it |
| `--no-build` | | Skip the build step (use existing artifacts) |

With none of `--host`, `--integration` and `--boot`, every kind runs.
`RUNNER_ARGS` apply to integration and boot tests.

```sh
quon test
quon test --host parse
quon test --timeout 120 -- -smp 4
```

### `quon explain copies`

List crates compiled more than once for a target across run entries, the
entries using each copy, and the feature differences behind the copies.
This inspects the build graph without compiling artifacts.

```sh
quon explain copies
```

### `quon manifest`

Print the Cargo workspace as Quon's manifest loader sees it. This is debug
output rather than a stable integration API. Tools should use
[`quon::Project`](../tooling/library.md).

## External subcommands

Unknown subcommands are dispatched to `quon-<name>` binaries on `$PATH`. For
example:

```sh
quon foo bar
```

This runs `quon-foo bar`, passing all remaining arguments. This mechanism
enables plugin development without modifying Quon itself.

Runners have their own plugins, `quon-runner-<name>` binaries that
`quon run` and `quon test` call. See
[Runner plugins](../running/runners.md#runner-plugins).
