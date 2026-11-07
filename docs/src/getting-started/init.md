# Generating quon.rs with quon init

`quon init` writes a `quon.rs` for a Cargo project you already have.
Run it in the directory that holds the root `Cargo.toml`: the workspace
root, or a package with no `[workspace]` table, which Quon treats as a
workspace of one, as Cargo does.

```sh
quon init                                  # build config only
quon init --target x86_64-unknown-none --bootloader limine --limine 11.4.1
quon init --dry-run                        # print instead of writing
```

It does not create a project in an empty directory, and it never
prompts. It refuses to replace an existing `quon.rs` unless you pass
`--force`.

## Host projects

Without `--target` or a single `build.target` in `.cargo/config.toml`,
`quon init` declares identifiable host packages for the host. Targets listed
in `rust-toolchain.toml` are installed components. They appear as hints and
do not select the build target.

A bin with a `*.ld` file or `memory.x` next to its manifest, or a bin source
containing `#![no_main]` or `#![no_std]`, needs an explicit target choice.
Its declaration stays commented out with a TODO until you assign one.
`--kernel` also leaves the named package pending when no target is selected.
The other host packages can build and run before those TODOs are filled in.

The host build declares every non-proc-macro member as a `Package`
for the host, and lists the same members in `q.host_tests()`:

```sh
quon build              # build every member for the host
quon run -- <args>      # build and run the bin
quon test               # unit tests, tests/ and doctests
```

`q.run` names the only bin target. With several, it is a
`// TODO:`.

The generated configuration uses Quon's `dev` and `release` profiles.
Workspace Cargo profile settings supply their baseline; `quon build -r`
selects `release`.

## What it reads for a kernel

| Setting | Source |
|---|---|
| Project name | The workspace directory's name |
| Project version | `workspace.package.version`, else the root package's `version`, else `0.1.0` |
| Target | `--target`, else a single `build.target` in `.cargo/config.toml` |
| Kernel package | `--kernel`, else the only member with a bare-metal bin, else the only member with any bin |
| `q.run` | The selected package's only bin, its `default-run`, or the bin named after the package; otherwise a TODO |
| Linker script | A `-Clink-arg=-T<path>` rustflag in `.cargo/config.toml`, else the only `*.ld` file next to the kernel's `Cargo.toml` |
| Kernel path on the ESP | The `path: boot():/...` line in `limine.conf` (or `KERNEL_PATH=` in `limine.cfg`), else `boot/kernel` |

Cargo metadata discovers workspace members and their targets without
resolving or downloading dependencies. Proc-macro members stay implicit
and build as dependencies where needed.

With a selected target, the generated configuration builds the selected
packages and libraries for it. When a firmware package is identifiable,
other ordinary bin packages get explicit host targets and host tests.
Review package assignments in mixed workspaces.

Repeated `--target` flags select the first target and leave the others as
hints for per-package assignments. A Cargo `build.target` array leaves the
target choice as a TODO; `init` does not choose a member of that array.

`--bootloader limine` or `--bootloader uefi` requests the boot and QEMU
setup. A target must also be selected. Without one, the generated file
leaves instructions to rerun `init` with `--target`. Other builds leave
the runner unspecified, so firmware can use a command runner such as
probe-rs.

## What it leaves to you

What the files do not say becomes a `// TODO:` comment. Packages with
unassigned targets remain commented out; declared host packages can build:

- packages that build only for another target (move them out of
  `LIBRARIES`);
- the linker script, when there is none or several;
- compiler flags that a direct build needs to declare explicitly;
- the runnable package or bin, when several candidates remain;
- the QEMU `isa-debug-exit` device and `success_exit_code`;
- the Limine release, when `--limine` is not given, and `limine.conf`,
  when the project root has none.

With `--bootloader limine` and the target `x86_64-unknown-none`, the
kernel package also gets `-Crelocation-model=static`. That target links a
position-independent executable by default, and Limine loads one only
with a `PT_DYNAMIC` segment.

## Flags

| Flag | Description |
|---|---|
| `--target <TRIPLE>` | Target triple or `.json` spec. Repeat it for more targets; the first is the default for assigned cross packages. |
| `--kernel <PACKAGE>` | The workspace member that holds the kernel. |
| `--bootloader limine\|uefi\|none` | `limine`: Limine boots the kernel from an ESP over UEFI. `uefi`: the kernel is a UEFI application at `EFI/BOOT/BOOTX64.EFI`. `none` (default): build config only, with the QEMU section commented out. |
| `--limine <VERSION>` | Pin this Limine release. Implies `--bootloader limine`. |
| `--force` | Overwrite an existing `quon.rs`. |
| `--dry-run` | Print the file to stdout instead of writing it. |

## Pinning Limine

`--limine 11.4.1` writes the `Download::limine` line with an empty SHA-256:

```rust,ignore
let limine = q.add(Download::limine("11.4.1", "BOOTX64.EFI", ""));
```

The first `quon build` fetches the file, fails, and prints its hash.
Check where the file came from, then paste the hash into `quon.rs`.
See [Limine Kernel](../cookbook/limine.md#pinning-limine).

Without `--limine`, the `Download::limine` line and the ESP entry that
uses it are
commented out, so the build runs without network access.
