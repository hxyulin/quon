# Testing

`quon test` runs three kinds of test, in this order:

| Kind | What Quon builds | Where it runs | Passes when |
|------|-------------------|---------------|-------------|
| Host tests | The lib and `harness = true` tests of each `q.host_tests()` package, with `--test`, and its doctests | On the host | The libtest executable or rustdoc exits with 0 |
| Integration tests | The `harness = false` tests in `tests/` of each declared `Package` | The profile's [test runner](./runners.md#a-separate-test-runner), one run per test | The runner exits with its success status |
| Boot tests | The run binary, built with the profile a `BootTest` names | That profile's test runner, one run per suite | The runner exits with its success status |

Host tests run first because they are the fastest and need no QEMU.
Every run happens even when an earlier one fails, and `quon test` ends
with one summary over all of them:

```text
test result: ok. passed: host 2 of 2, integration 1 of 1, boot 1 of 1
```

`--host`, `--integration` and `--boot` select kinds; with none of them,
every kind runs. The filter argument goes to each host test executable
as libtest's filter, and selects integration and boot tests by name.

## Host tests

Code that does not depend on the machine, such as parsers, allocators'
bookkeeping or page-table arithmetic, can be tested on the host with
the libtest harness and `std`. List the packages whose tests to run:

```rust,ignore
q.host_tests().package("acpi").package("elf");
```

`.packages([..])` adds several at once.
`.package_with_features(name, [..])` adds one with features; see
[Features](#features).

For compatible packages, Cargo builds the host test executables with
`cargo test --no-run`. Quon then runs each executable from its package's
directory and reports its result. Targets with `test = false` stay out,
so a firmware bin can disable its host tests. The package must compile
for the host. A package does not need a `Package` declaration to have
host tests.

Host tests resolve separately from firmware, build scripts and proc
macros. Ordinary packages resolve together, including their dev-dependencies
and default features. Each explicit feature selection resolves on its own.
Optimisation and debug settings come from the active Quon profile.
The package's firmware linker script, compiler flags and config injection
do not apply to its host tests.

Cargo supplies compile-time `CARGO_BIN_EXE_<name>` and `CARGO_TARGET_TMPDIR`
values for integration tests. Runtime environments include package metadata,
build-script environment values and library search paths. Names in Quon's
output retain the `@host-test`, `@test` and `@bin-test` suffixes.

Host-test selections requiring Quon's target selection, including
feature-gated test targets, remain on the direct backend. Editable vendor
workspaces also keep direct compilation. The direct backend retains its
existing restrictions on proc-macro packages and custom test harnesses.
Groups mixing libraries with enabled and disabled doctests also stay direct.
Cargo's explicit `--doc` would force the disabled doctests; dropping those
packages from the command would change the group's feature unification.

### Features

The packages listed with `.package` resolve together, as
`cargo test -p a -p b` does: a dependency they share gets the union of
the features they ask for. When two packages ask for features that
exclude each other, such as two chip features of one HAL, list them
with their features instead:

```rust,ignore
q.host_tests()
    .package("protocol")
    .package_with_features("board-a", ["host"])
    .package_with_features("board-b", ["host"]);
```

Each package listed this way resolves on its own, as
`cargo test -p board-a --features host` does, so its features reach no
other host test. These Cargo invocations use separate cache directories, so incompatible
chip features cannot merge. Each invocation caches its dependency closure.

### Environment

Tests that read an environment variable at run time, the way Cargo's
`[env]` table would set it, get it from `q.host_tests()`:

```rust,ignore
q.host_tests()
    .package("my-tool")
    .env("RUST_LOG", "debug")
    .env_path("MY_TOOL_HOME", "build/my-tool-home");
```

`.env_path` makes the path absolute against the project root, since each
test runs from its own package directory. Both apply to every host test
run, doctests included, when it runs. They do not reach `env!`, which
reads variables at compile time.

### Doctests

After the host test executables, Quon asks Cargo to run doctests once per
feature domain. Ordinary packages share a command; packages with explicit
feature selections keep separate commands. This preserves the same feature
union as the test build. Cargo continues after a package's doctests fail. The filter
and host-test environment also apply. Cargo supplies rustdoc's dependencies,
build-script output and `OUT_DIR`. Doctest names are relative to the workspace,
as in `calc/src/lib.rs - add (line 6)`.

A lib with `doctest = false` gets no doctest run. Compatible groups whose
libraries all enable doctests use the grouped Cargo command; mixed groups
use direct rustdoc commands for the enabled libraries. Selections that
disable library unit tests while retaining doctests stay
on the direct backend, which skips those doctests and reports a warning.
Doctests compile whenever they run, including under `--no-build`.
`--dry-run` prints the Cargo command before the first build.

For packages using direct compilation, Quon stores the rustdoc command
beside the unit-test executable. That command is available only after a
successful build; dry runs show its expected file path until then.

## Integration tests

A kernel's integration test is a whole kernel image: its own entry point,
its own panic handler, and the kernel library linked in. `quon test`
builds each one and runs it with the profile's test runner on its own, so
under QEMU a test starts from a fresh machine and may end the run, for
example by faulting on purpose. Under a QEMU runner with UEFI boot, each
test boots from its own copy of the ESP.

### Declaring a test

Tests live in `tests/` of a package declared with `Package::new(..)`,
the same place Cargo looks. Each needs `harness = false`, because the
libtest harness needs `std`:

```toml
[[test]]
name = "heap"
harness = false
```

Quon skips a test without `harness = false` and warns about it,
unless the package is in `q.host_tests()`, which runs it on the host.
The test builds like the package's bin: it links the package's lib,
its normal dependencies and its dev-dependencies, and takes the
package's linker script, rustc flags and config crate. Quon also passes
`--cfg test`, as Cargo does.

Compatible test images compile through Cargo and use Quon's runner. Cargo
also builds the package's binaries while compiling integration tests. Put
domain-wide flags on the `Target`; use Cargo build-script link arguments
for a linker script that those binaries and test images share. Quon keeps
the direct backend when per-package flags cannot cover Cargo's implicit
compilations. It does not build integration images during a normal build.

### Dev-dependencies

A test can use the package's `[dev-dependencies]`, including
`[target.'cfg(...)'.dev-dependencies]` tables matched against the
package's target, and proc macros, which build for the host:

```toml
[dev-dependencies]
ktest = { path = "../ktest" }
```

Quon resolves features the way `cargo build` and `cargo test` do:

- A normal `quon build` ignores dev-dependencies.
- The tests' resolve adds the dev-dependencies of the packages that
  have tests, and their features unify with the normal dependencies'.

In direct compilation, when a dev-dependency turns on a feature of a crate the kernel also
uses, that crate builds twice: once for the kernel and once, with the
extra feature, for the tests. The second copy takes the suffix
`@test-pass` in the build output, as does each crate that depends on
it, such as the package's lib. Crates the dev-dependencies leave
unchanged build once.

Cargo manages those dependency variants inside its own cache. Its test
build can also compile normal binaries with the test build's feature
union. A later normal `quon build` asks Cargo for the non-test closure
again. Cargo-owned intermediate crates do not use Quon's `@test-pass`
names.

Only the dev-dependencies of a package declared with `Package::new(..)`
apply. Those of its dependencies never do, as in Cargo.

A test file defines what the kernel binary defines, such as the entry
symbol and the `#[panic_handler]`, and reports its result through the
exit status, for example with QEMU's `isa-debug-exit` device:

```rust,ignore
#![no_std]
#![no_main]

// The entry symbol the bootloader jumps to, as in the kernel binary.
#[unsafe(no_mangle)]
extern "C" fn kmain() -> ! {
    // The kernel library boots and then calls `main`.
    unsafe { kernel::start(main) }
}

fn main() {
    assert_eq!(2 + 2, 4);
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    kernel::panic::handle(info)
}
```

### How a test boots

`quon test` boots a test the way `quon run` boots the binary `q.run`
names, with the test binary in its place:

- **UEFI:** Quon copies the built ESP that holds the run binary to
  `esp/<esp>.tests/<test>/` and replaces each entry whose source is the
  run binary with the test binary. `quon.rs` needs no extra setup.
- **Direct boot:** the test binary is passed as `-kernel`.
- **BIOS boot** is not supported, since the disk image is built once.

A test passes when the runner exits with its `.success_exit_code(...)`, or 0
when that is unset. A test that runs past its timeout fails. Tests run
one at a time, since they share the profile's OVMF variables file.

## Boot tests

A kernel can carry its own test runner: tests registered in the kernel
image that run after boot, selected by a config option. A boot test
suite builds a profile that turns the runner on and boots it:

```rust,ignore
let ktest = q.add(opt::bool("KTEST"));
let on = q.add(Preset::new("ktest").set(&ktest, true));
let dev = q.profile("dev");
let test = q.add(Profile::new("test").inherits(&dev).preset(&on));

q.add(BootTest::new("ktest", &test));
```

`quon test` builds the suite's profile and boots the run binary with its
test runner, falling back to its normal runner. The suite passes when the runner exits with
the runner's `.success_exit_code(...)`, or 0 when that is unset, within the
timeout. Quon reports the suite as one result; the kernel's own
output shows which of its tests ran. The filter selects suites by name
and does not reach the kernel.

The profile builds into its own output directory, so building it does
not evict the active profile's build.

## Which commands build tests

`quon build` and `quon run` skip test crates, the dev-dependencies,
and the `@test-pass` and `@host-test` copies, so a broken test does not
break the build. `quon check` and `quon clippy` include them, as
`cargo clippy --all-targets` does, and `quon test` builds them.
