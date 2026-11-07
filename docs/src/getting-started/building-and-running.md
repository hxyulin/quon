# Building and running

This page covers the core CLI commands for compiling, running, and maintaining
your Quon project.

## Build

```sh
quon build
```

Builds the selected run entry, or all entries when no default is selected.
Cargo compiles compatible package closures; Quon drives `rustc` directly
for custom sysroots and settings that need the direct backend. Builtin
targets link the toolchain's prebuilt `core`, `alloc` and `compiler_builtins`.
Custom targets, and builtin ones declared with `.build_std()`, get a sysroot
compiled from source.

Cargo's internal cache is under `build/cargo/`. Quon publishes outputs
under `build/cross/<target>/<profile>/` or `build/host/`, where build steps
and runners find them. See [How Quon builds your code](../build-system/how-it-works.md).

With several entries, name one explicitly, for example
`quon build sentry-chassis`. The [Fleet and Hadron walkthrough](../cookbook/fleet-and-hadron.md)
shows both a firmware build and a kernel with userspace and image assembly.

## Run

```sh
quon run
```

Builds the project (if needed) and starts the binary that `q.run`
names, with the [runner](../running/runners.md) that
`q.run(..).runner(..)` names, such as a QEMU runner declared with
`q.add(Qemu::new(..))`. Without a runner, `quon run` runs a host binary
directly.

To pass extra arguments directly to QEMU, place them after `--`:

```sh
quon run -- -serial mon:stdio -d int
```

## Check

```sh
quon check
```

Performs a metadata-only pass with the selected Cargo or direct backend,
including test targets. It checks types without linking final executables
or assembling images. Host build scripts and proc macros still need
executable code to do their work.

## Clippy

```sh
quon clippy
```

Uses Cargo's Clippy integration or direct `clippy-driver` invocations with
the project's target and profile settings. Requires the `clippy` component.
Build steps, ESP assembly and runners do not execute during linting.

## Format

```sh
quon fmt
```

Runs `rustfmt` on your project sources. To verify formatting without modifying
files (useful in CI), pass the check flag:

```sh
quon fmt --check
```

## Clean

```sh
quon clean
```

Removes the `build/` directory. To remove build artifacts but preserve the
compiled sysroot (which is expensive to rebuild), use:

```sh
quon clean --keep-sysroot
```

## Configure

```sh
quon configure
```

Generates a `rust-project.json` file for rust-analyzer. This gives your editor
full knowledge of the crate graph, sysroot paths, and compiler flags, enabling
accurate completions, diagnostics, and go-to-definition in bare-metal code.

## Common flags

These flags apply to most commands:

| Flag | Description |
|------|-------------|
| `-p <profile>` | Select a build profile (e.g., `-p release`). Defaults to the profile `q.default_profile` names, else `dev`. |
| `-r` | Select the `release` profile. Shorthand for `-p release`. |
| `-t <target>` | Select a declared Quon target name, which can differ from its triple. |
| `-j <N>` | Set the number of parallel jobs (e.g., `-j 4`). |

### Example: release build

```sh
quon build -r
```

### Example: build for a different target

```sh
quon build -t aarch64-unknown-none
```

## Setting a default profile

Without `-p` or `-r`, Quon builds with `dev`. To pick another profile,
name it in your `quon.rs`:

```rust,ignore
let debug = q.add(Profile::new("debug").opt_level(1).debug_info(true));
q.default_profile(&debug);
```
