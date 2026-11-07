# Building Fleet and Hadron

Fleet's `build/quon` branch and Hadron use the same Quon API for different
builds. Fleet declares STM32 firmware entries and probe-rs runners. Hadron
declares a kernel, userspace, an initramfs and a QEMU runner.

This page describes the current Quon CLI against those configurations.
Fleet's `cargo xtask` embeds the Quon revision pinned in its own Cargo
manifest and lockfile. Installing a newer CLI does not update that library.

## Choose the Quon version

To use a local Quon checkout, build it and put its binary on `PATH`:

```sh
# From the Quon repository:
cargo build -p quon
export PATH="$PWD/target/debug:$PATH"
quon --version
```

Then change to the Fleet `build/quon` checkout or Hadron root. Their
`rust-toolchain.toml` selects the compiler used for project builds and
`quon.rs`, independently of the compiler that built the Quon executable.
Install the declared targets and components before building.

## Fleet

Run these commands from Fleet's `build/quon` checkout:

```sh
quon build sentry-chassis
quon build sentry-chassis --release
quon build                         # all entries, unless RUN selects one
quon test --host
quon check sentry-chassis
quon clippy sentry-chassis -- -D warnings
quon explain copies
```

`quon.rs` reads Cargo workspace members. A package's BSP dependency selects
its MCU and compiler target. Removing `-board` from the package name gives
the run entry name, such as `sentry-chassis` for `sentry-chassis-board`.

| BSP | MCU | Quon target name | rustc target triple |
|---|---|---|---|
| `dm-mc02` | STM32H723 | `cortex-m7` | `thumbv7em-none-eabihf` |
| `rm-c` | STM32F407 | `cortex-m4` | `thumbv7em-none-eabihf` |

The named target passes `-Ctarget-cpu` to the complete target dependency
closure, including the BSP and HAL. The same triple therefore has separate
CPU flags, feature resolution and artifacts. Build scripts and proc macros
compile for the host. Both MCU targets use the toolchain's prebuilt
libraries; Quon does not build a custom sysroot for them.

Each firmware package also has package-level linker flags for `link.x`
and `defmt.x`. The packages contain both libraries and binaries. The
current planner conservatively selects direct compilation because those
flags must remain correct when a package's library is built as a dependency.
Quon resolves the selected entry's Cargo manifests and assembles its rustc
commands; Cargo still supplies locked registry and git source locations.

That choice is specific to the current configuration. Compatible domains
can use Cargo automatically. `quon -v build sentry-chassis` prints the
actual backend reason; there is no global policy against using Cargo.

Host tests have separate feature resolution from firmware. The ordinary
host-test packages use one Cargo domain; `dm-mc02` and `rm-c` each have a
separate `host` feature selection so their chip features do not mix. Cargo
builds those test executables; Quon runs them and invokes their doctests.

Cargo's root `[profile.dev]` and `[profile.release]` provide the baseline.
Fleet also explicitly sets dev opt-level 1 and release opt-level `s`, debug
info and thin LTO in `quon.rs`. Those Quon overrides win.

Published firmware is under
`build/cross/<cpu>/<profile>/final/<binary_name>`, with hyphens in the binary
name replaced by underscores. For example:

```text
build/cross/cortex-m7/dev/final/sentry_chassis_board
```

Tools should query `quon::Project::artifact` rather than reconstructing this
path. With a `RUN` setting, a bare CLI command selects that entry; the CLI
does not read xtask's saved `.xtask-state/selected` board.

### Running and xtask

`quon run sentry-chassis` builds first, then executes the configured
`probe-rs run --chip ... <binary>` command. This flashes hardware.

The Fleet wrappers use their embedded Quon library:

```sh
cargo xtask build sentry-chassis --release
cargo xtask test
cargo xtask run sentry-chassis --release
```

Unlike `quon run`, `cargo xtask run` uses an already-built ELF and does not
build it first. The wrappers also own board selection, flash/attach options
and editor setup. See Fleet's `xtask/README.md`. Updating the pinned Quon
dependency is a separate change from testing the standalone CLI.

## Hadron

Run these commands from Hadron's root, inside its development shell:

```sh
quon build
quon run
quon test
quon test --host
quon test --integration
quon test --boot
quon check
quon clippy -- -D warnings
```

The build has three compilation parts:

| Part | Quon target | Compiler settings and backend |
|---|---|---|
| Kernel and its dependencies | `kernel` | Cargo, `x86_64-unknown-none`, static relocation |
| `/init` and its dependencies | `userspace` | Cargo, same triple, static relocation and small code model |
| `mkinitramfs` and host tests | Host | Direct compilation for the current mixed-doctest host group |

The kernel and userspace have different named domains and Cargo cache
directories. A flag for userspace cannot change the kernel's dependencies.
Both use prebuilt target libraries, with no Quon-built sysroot.

`q.cargo_workspace(".").config_source()` writes resolved constants to a
file keyed by its contents and exposes its path as `QUON_CONFIG_RS`.
`kernel/config` is the normal Cargo dependency `hadron-config`; it includes
that file. Cargo therefore tracks configuration changes through `env!`
and `include!`. Quon's published artifact identities also distinguish the
constants, including overrides under the same profile.

The kernel's Cargo build script tracks `kernel.ld` and emits link arguments
for both its normal binary and its `harness = false` test images. This also
covers the normal binaries Cargo builds implicitly for integration tests.

After compilation, Quon builds the remaining artifacts:

1. Run the host `mkinitramfs` tool with sorted `rootfs/` files and the built
   userspace `init` as inputs. It writes `initramfs.cpio`, containing `/init`.
2. Fetch the pinned Limine `BOOTX64.EFI` if needed and check its SHA-256.
3. Assemble the ESP with Limine, `limine.conf`, the kernel and initramfs.
4. For `quon run`, resolve OVMF and launch QEMU. Limine loads the kernel and
   initramfs; the kernel starts `/init` in userspace.

Main published executables are:

```text
build/cross/kernel/dev/final/kernel
build/cross/userspace/dev/final/init
```

Cargo keeps its internal artifacts under `build/cargo/<domain-hash>/`.
Quon checks or restores its published copies before downstream steps use
them. An unchanged build still asks Cargo to check freshness.
The plain `final/<name>` paths refer to the selected build; hash-bearing
artifacts keep the configuration variants apart.

### Configuration and tests

```sh
quon run -p test
QUON_KTEST=true quon run
QUON_KTEST_IGNORED=true quon run -p test
quon configure -p test
```

The `test` profile inherits dev and enables the `KTEST` preset. The
environment form enables the same option for one invocation of the current
profile. A later normal `quon run` restores the normal configuration.

`quon test` runs the host tests, boots the Cargo-built `heap` integration
image from its own ESP copy, then builds the test profile and boots its
kernel test suite. The runner's success status is 33, from QEMU's
`isa-debug-exit`; Quon translates that to command success.

Hadron's host-test libraries mix enabled and disabled doctests, so that
group stays direct. Cargo's explicit `--doc` would force disabled tests;
removing packages from a grouped command would change feature unification.
Only enabled doctests run on the direct path.
