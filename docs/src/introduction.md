# Introduction

Quon is a declarative build system for Rust. It reads a Cargo
workspace, uses Cargo for compatible packages and direct `rustc` compilation
for settings Cargo cannot express, and carries a
project from configuration through compilation to the binary running:
on the host, through a command, or under QEMU. The build is declared in
one Rust file, `quon.rs`, next to the workspace's `Cargo.toml`.

![An earlier Quon build and test of the Hadron kernel](images/hadron-build.gif)

The recording predates Cargo-backed compilation. The current paths are
described in [Building Fleet and Hadron](./cookbook/fleet-and-hadron.md).

**What does it add to Cargo?** Cargo builds one target per invocation
and stops at the compiled binary. Quon builds several targets in one
graph, compiles sysroots (`core`, `alloc`, `compiler_builtins`) for
targets that have none, and runs the steps after compiling: linker
scripts, file copies, image tools, ESP layout and QEMU runs. It also
has Kconfig-style typed config options, which Cargo features cannot
express.

**Does it replace Cargo.toml?** No. Quon reads dependencies, features,
editions, lints and build scripts from the manifests on every build.
`quon.rs` adds target assignments, compiler overrides, typed configuration,
runners and post-build steps. Cargo profiles supply the build baseline.
`quon init` writes a starting configuration for an existing project.
Cargo remains usable alongside Quon; a library using Quon's generated
constants needs `QUON_CONFIG_RS` when built outside Quon.

**Who is it for?** Projects whose build goes past `cargo build`:
kernels, hypervisors, bootloaders and firmware, and also host tools and
libraries that want one command to build, run and test. Quon builds
and tests itself from its own `quon.rs`. It is kernel-agnostic: it
assumes no target triple, bootloader or boot protocol. It works on
stable Rust; only custom `.json` targets need nightly. The project is under active development; expect
rough edges and API changes.

Ready to try it? Head to [Installation](./getting-started/installation.md)
or [Generating quon.rs](./getting-started/init.md).
