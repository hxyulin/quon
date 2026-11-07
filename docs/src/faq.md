# FAQ

## Why not just use Cargo?

Quon uses Cargo to compile compatible package dependency closures. It
retains direct compilation for custom sysroots and per-crate settings that
Cargo cannot express. It reads manifests on every build. It adds what Cargo leaves to scripts:

- **Several targets in one build**, each package or crate for its own
  triple.
- **Custom sysroot compilation** without the unstable `-Zbuild-std`
  flag, with control over the flags.
- **Per-crate compiler flags** and linker scripts.
- **Post-build steps and runners**: image assembly, ESP layout, and
  `quon run`/`quon test` on the host, through a command or in QEMU.

For a project that needs none of this, Cargo is enough.

## What Rust toolchain do I need?

Rust 1.99 or later. Stable works for host builds and for built-in
targets such as `x86_64-unknown-none`. A custom target-spec `.json`
needs nightly, because rustc accepts one only with `-Zunstable-options`.

A builtin target must be installed, since its crates link the
toolchain's prebuilt standard library. Custom JSON targets and targets
declared with `.build_std()` need the `rust-src` component instead,
because Quon builds their sysroot. If your project includes a
`rust-toolchain.toml`, rustup installs and uses the toolchain it names,
with the targets and components it lists.

```sh
rustup target add x86_64-unknown-none
rustup component add rust-src
```

## How do I add a new target?

Build a `Target` value and pass it to the packages or crates that
build for it:

```rust,ignore
let arm = Target::builtin("aarch64-unknown-none");
q.add(Package::new("kernel-arm").target(&arm));
```

For a custom target spec, give the path to the JSON file, relative to
the project root:

```rust,ignore
let custom = Target::spec("my-custom-target", "targets/my-custom-target.json");
```

`q.default_target(&t)` sets the target for every package and crate
that names none. Targets with prebuilt libraries use the toolchain's
sysroot; custom targets and `.build_std()` get a sysroot per Quon target
name. A profile has a primary target and can also build dependencies and
artifacts for other targets; see
[The target profiles build for](./configuration/projects-targets-profiles.md#the-target-profiles-build-for).

## Where are build artifacts?

In the `build/` directory under your project root:

| Path | Contents |
|------|----------|
| `build/cargo/<domain-hash>/` | Cargo's internal cache for a target and feature domain |
| `build/cross/<target>/<profile>/deps/` | Compiled crate outputs |
| `build/cross/<target>/<profile>/final/` | Published executables under their plain names |
| `build/sysroot/<target>/` | Custom sysroot (`core`, `alloc`, `compiler_builtins`) |
| `build/tool/check/` | `quon check` output |
| `build/tool/clippy/` | `quon clippy` output |

## How do I use Quon with an existing project?

Run `quon init` in the directory with the root `Cargo.toml`. It
writes a `quon.rs` from Cargo metadata. An explicit `--target` or a
single Cargo `build.target` selects the build target. Installed targets
remain hints, and uncertain firmware assignments become TODOs. Boot
templates require an explicit bootloader request. See
[Generating quon.rs](./getting-started/init.md). Quon needs no
changes to your Rust source code.

## Can I use Quon for projects that are not kernels?

Yes. A project with no target builds for the build machine, and
`quon run` runs the binary directly. Quon's own repository builds
this way. For bare-metal projects other than kernels (firmware,
bootloaders, embedded images), declare their targets as for a kernel.

## How do I integrate with CI?

Quon is a single binary. Install it in CI the same way as locally:

```sh
cargo install --path crates/quon
quon build -j 1    # Serial Quon scheduling for easier diagnosis
```

Useful CI checks:

- `quon fmt --check` -- enforce formatting
- `quon clippy` -- lint all crates
- `quon vendor --check` -- verify vendored dependencies have not drifted
- `quon check` -- fast metadata-only build verification

## How do I vendor dependencies?

```sh
quon vendor           # Populate ./vendor/ and write quon.lock
```

Commit both `vendor/` and `quon.lock` to version control. Subsequent builds
use vendored sources for explicit `Dependency` declarations. For workspace
packages, opt in with `q.cargo_workspace(".").vendored("vendor")`.
Use `quon vendor --check` in CI to ensure the
vendor tree stays in sync. See [Dependencies](./configuration/dependencies.md)
for details.

## How do I debug my kernel in QEMU?

Use the `--gdb` flag:

```sh
quon run --gdb
```

This starts QEMU with a GDB server, halted at the first instruction. Connect
from another terminal:

```sh
gdb -ex "target remote :1234" build/cross/<target>/<profile>/final/kernel
```

## How do I pass extra flags to QEMU?

Arguments after `--` are forwarded to QEMU verbatim:

```sh
quon run -- -d int -no-reboot
```

## How do I see what rustc commands Quon runs?

Use the `--verbose` flag:

```sh
quon build --verbose
```

For Cargo builds, this prints the Cargo command and asks Cargo for its
verbose compiler output. For direct builds, it prints freshness decisions
and includes the full rustc command when compilation fails.
