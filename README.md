# Quon

Quon is a declarative build system for Rust. It reads your Cargo
workspace, uses Cargo for compatible package builds, and handles the parts
Cargo leaves to shell scripts: several targets in one build, custom targets and
sysroots, linker scripts, post-build steps, and runners such as QEMU.
Configurations needing custom sysroots or injected dependencies use direct
`rustc` compilation. The whole build is described in `quon.rs`, a Rust file
that lives next to your `Cargo.toml`.

![An earlier Quon build and test of the Hadron kernel](docs/src/images/hadron-build.gif)

<sub>This recording predates Cargo-backed compilation. Current Hadron builds
use Cargo for the kernel, userspace and integration images, with prebuilt
target libraries. Quon assembles the initramfs and ESP and boots QEMU.
Played at 2x. See the [Fleet and Hadron walkthrough](docs/src/cookbook/fleet-and-hadron.md).</sub>

## Drop it into a Cargo project

![quon init, quon run and quon test in a new Cargo project](docs/src/images/cargo-project.svg)

`quon init` reads Cargo metadata and writes a `quon.rs`. Host packages
can build and run immediately. Firmware packages need an explicit target
or Cargo `build.target`; installed toolchain targets stay as hints.
Bootloader flags request the QEMU setup, with linker and boot paths read
from the project files. Unknown assignments become TODOs.

`Cargo.toml` stays the source of truth. Quon reads dependencies,
features, editions, lints and build scripts from the manifests on every
build, and writes to `build/`. Cargo remains usable beside Quon. A library
using Quon's generated constants needs `QUON_CONFIG_RS` when built outside
Quon; see [configuration dependencies](docs/src/configuration/config-options.md#a-cargo-configuration-dependency).

Quon builds itself from its [`quon.rs`](quon.rs), and `quon test` runs
the same tests as `cargo test`.

## Why Quon?

Cargo builds one target per invocation and stops at the compiled
binary. Quon covers what comes before and after:

- **Several targets in one build.** A UEFI bootloader, a kernel and the
  host tools they need build together, each package for its own target.
- **Custom sysroots.** For a target with no prebuilt standard library,
  Quon builds `core`, `alloc` and `compiler_builtins` from source with
  the flags you choose, without `-Zbuild-std`.
- **Steps after compiling.** Linker scripts, file copies, image tools
  and EFI System Partition layout are declared next to the crates they
  use.
- **Runners.** `quon run` and `quon test` start the binary on the
  host, through any command, or under QEMU with UEFI, direct-kernel or
  BIOS boot.
- **Typed config options.** Kconfig-style booleans, numbers, strings
  and choices, with dependencies, ranges and presets, become `cfg`
  flags and typed constants. Cargo packages can consume the constants
  through a normal workspace dependency with `.config_source()`.

The output looks like Cargo's: `Compiling`, a progress bar for the
crates in flight, and `Finished` with the profile and cache counts.

## Quick start

**Requirements:**

- Rust 1.99 or later. Stable works, except for custom `.json` targets,
  which need nightly.
- Each builtin target you build for (`rustup target add <triple>`),
  and the `rust-src` component for targets Quon builds a sysroot for.
- QEMU, only for a QEMU runner.
- `quon-kconfig`, only for projects using `q.include_kconfig(...)`.
  Install it with `cargo install --git https://github.com/hxyulin/quon.git quon-kconfig`,
  or set `QUON_KCONFIG` to its executable path.

**Install:**

```sh
cargo install --git https://github.com/hxyulin/quon.git quon
```

**Generate `quon.rs`:**

```sh
cd my-project            # the directory with the root Cargo.toml
quon init               # host packages, with target TODOs for firmware
quon init --target x86_64-unknown-none --bootloader limine --limine 11.4.1
```

`quon init` leaves a `// TODO:` comment for each setting it cannot
find. See [Generating quon.rs](docs/src/getting-started/init.md).

**Build and run:**

```sh
quon build              # build the selected entry, or all entries
quon build -r           # with the release profile
quon run -- <args>      # build, then start the run binary through its runner
quon test               # host unit tests, tests/, doctests, QEMU tests
quon check              # metadata-only check pass
quon configure          # write rust-project.json for rust-analyzer
```

## A kernel `quon.rs`

```rust
use quon_config::prelude::*;

pub fn config(q: &mut Quon) -> Result<()> {
    q.project("my-kernel", "0.1.0");
    q.cargo_workspace(".");
    q.default_target(&Target::builtin("x86_64-unknown-none"));

    let kernel = q.add(Package::new("kernel").linker_script("crates/kernel/kernel.ld"));
    let qemu = q.add(
        Qemu::new("qemu-system-x86_64")
            .machine("q35")
            .memory_mb(128)
            .cores(1)
            .serial(Serial::Stdio),
    );
    q.run(&kernel).runner(&qemu);
    Ok(())
}
```

`q.add` declares a package, runner or other item and returns a handle
that other declarations take. The `dev` and `release` profiles are
built in, and build for the target of what `q.run` starts.

See [the quon.rs guide](docs/src/configuration/quon-rs.md) for the
full API, including how to
[split config across files](docs/src/configuration/quon-rs.md#splitting-config-across-files).

For explicit action dependencies and named command steps, use the
[`build(&mut Build)` API](docs/src/configuration/build-graph.md).

## Features

- **Cargo and direct compilation**: Cargo owns compatible dependency closures.
  Direct builds keep per-crate flag assembly from the Cargo
  manifests
- **Host and cross builds**: each package builds for the host, a
  builtin target or a `.json` target
- **Custom sysroot compilation**: `core`, `alloc` and
  `compiler_builtins` built for your target
- **Kconfig-style options**: typed options with defaults, ranges,
  dependencies and presets
- **Configuration overrides**: `quon.rs` defaults, a `.quon-config`
  file and `QUON_*` environment variables
- **Build cache**: Cargo tracks its own builds; direct compilation uses
  mtime and BLAKE3 checks and rebuilds when the toolchain changes
- **Parallel scheduler**: a dependency graph run by a worker pool
- **Dependency vendoring**: `quon vendor` with a lockfile and
  fingerprints
- **Runners**: the host, a command, or QEMU with OVMF, a GDB server and
  timeouts
- **Testing**: unit tests, `tests/`, doctests, QEMU integration tests
  and boot tests from one `quon test`
- **rust-analyzer integration**: `quon configure` writes
  `rust-project.json`
- **Build steps**: host tools that Quon builds and runs to produce
  files, cached like crates
- **ESP assembly**: EFI System Partition layout for UEFI boot
- **External plugins**: `quon foo` runs `quon-foo` from `$PATH`, and
  a `Plugin::new("x")` runner asks `quon-runner-x` for its command

## Documentation

The full documentation is in [`docs/`](docs/), built with
[mdbook](https://rust-lang.github.io/mdBook/):

```sh
cd docs && mdbook serve
```

For the commands and compilation paths used by STM32 firmware and a kernel,
see [Building Fleet and Hadron](docs/src/cookbook/fleet-and-hadron.md).

## License

Quon is licensed under either of

- [Apache License, Version 2.0](LICENSE-APACHE)
- [MIT license](LICENSE-MIT)

at your option.
