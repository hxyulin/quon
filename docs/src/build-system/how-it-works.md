# How Quon builds your code

Quon schedules Rust compilation together with generated configuration,
build steps, images and runners. It uses Cargo for compatible package
builds and drives rustc directly where the configuration requires it.

## Evaluate and select

Quon compiles and runs `quon.rs`, selects the requested run entry, and
reads the workspace's manifests. It selects a compiler backend before
expanding package dependencies.

A Cargo build owns a complete package dependency closure. Quon records
its declared outputs without expanding its dependencies into compilation
units. Cargo resolves features, compiles proc macros, runs build scripts
and checks freshness.

A direct build expands packages through Quon's manifest loader and
feature resolver, then builds one compilation unit at a time. Explicit
`Crate` declarations always use this path.

## Backend selection

Compatible `Package` declarations use Cargo automatically. Each Quon
target and selected run entry retains its own feature selection. Named
targets with the same triple but different CPU flags stay separate.
Host tests resolve separately from firmware. Each
`package_with_features` host-test selection gets its own Cargo build.

A package domain stays direct when it needs:

- A custom sysroot, including `.build_std()`.
- An injected configuration dependency through `.link_config()`.
- Per-package library flags that must also apply when another package
  builds that library as a dependency.
- Compiler inputs supplied through `artifact_env` or `artifact_deps`,
  per-group flags, or a configuration-gated package.
- Host runner integration tests, cross tests using libtest, or target
  selections that cannot be expressed without changing feature behavior.
- Integration images with per-package flags or linker scripts that cannot
  reach the package binaries Cargo builds implicitly for those tests.
- Host-test groups mixing libraries with enabled and disabled doctests.
  Cargo's explicit `--doc` forces disabled doctests; removing packages from
  that invocation would change the group's feature unification.
- Editable sources from `.vendored(...)`. Cargo validates those files
  against archive checksums; Quon's vendor mode permits local edits.

The current implementation also keeps proc-macro roots and several
package roots with different final-target flags direct. Proc macros
inside a Cargo dependency closure are built by Cargo normally.

Cross-target `harness = false` integration images can use Cargo. Put flags
that belong to the complete compilation domain on a named `Target`. For
linker scripts needed by a package's binaries and integration images, use a
Cargo build script with `rustc-link-arg-bin`, `rustc-link-arg-tests` and
`rerun-if-changed`. Cargo then applies the script when it builds implicit
binaries too. Quon builds these images only for tests, check and Clippy, and
boots the reported artifacts with the configured runner.

For a configuration dependency Cargo can track, use
`.config_source()` and an ordinary workspace library, as described in
[Config options](../configuration/config-options.md#a-cargo-configuration-dependency).

`quon -v build` reports direct-backend reasons and Cargo invocations.
A Cargo error fails the build. Quon does not retry with another backend.

## Resolve and schedule

Quon flattens profiles and resolves configuration options before building
the dependency graph. Nodes represent Cargo builds, direct compilation,
sysroots, generated configuration, build steps, ESPs and images. An output
must finish before a step or image that consumes it can start.

Direct compilation uses Quon's worker pool. A Cargo job reserves the pool
and receives the full `-j` budget for its own compiler scheduler. This
keeps the two schedulers from oversubscribing the machine. Separate Cargo
domains run in sequence; Cargo compiles within each domain in parallel.

## Compile and publish

Cargo runs from the workspace root, preserving its configuration and
source replacements. Cargo profile settings supply the baseline; explicit
Quon profile settings override its global settings. Cargo retains its package
and build overrides. Quon translates target flags.
Final-target flags use `cargo rustc`, which leaves dependency compiler
invocations alone. For Clippy with final-target flags, Cargo invokes the
Clippy compiler directly through its `RUSTC` setting, keeping those flags
away from host build scripts.

Cargo uses `build/cargo/` for its internal outputs. Quon reads Cargo's
artifact messages and copies successful declared outputs to its predictable
artifact paths. `Project::artifact()`, build steps, images and runners use
those paths. Missing or modified copies are restored even when Cargo
reports the original artifact as fresh. Each consumer depends directly on
the Cargo job and selects its named output; there is no forwarding compile
job for a Cargo output.

Cargo checks freshness on every invocation. Quon adds no source cache in
front of it. The content of a declared linker script becomes part of the
final compiler invocation's fingerprint, so editing it relinks the output.
Changes to `q.env` also reach Cargo's fingerprints. Existing lockfiles are
used with `--locked`; Cargo creates one when the workspace has none.

Direct units use Quon's fingerprints and rustc depfiles, as described in
[Build cache](./build-cache.md). Custom targets build their sysroots before
compiling dependent units. Build steps, raw-binary conversion, images and
runners remain Quon's responsibility with either backend.
