# Installation

## Requirements

- **Rust 1.99 or later.** Stable works, except for custom target-spec
  `.json` files, which need nightly.
- **Each builtin target you build for**, installed with
  `rustup target add <triple>`. Quon links its prebuilt `core`,
  `alloc` and `compiler_builtins`.
- **The `rust-src` component**, for custom JSON targets and targets
  declared with `.build_std()`. Quon compiles their sysroots from
  source.
- **Optional Rust components:** `clippy` (for `quon clippy`), `rustfmt` (for
  `quon fmt`), and `rust-analyzer` (for IDE integration via
  `quon configure`).
- **QEMU** -- needed for QEMU runners. Host binaries and command runners
  do not need it, and compiling alone does not start it.
- **curl** -- needed when the build declares a download, such as Limine.
- **quon-kconfig** -- needed for `q.include_kconfig(...)`. Install it
  alongside the CLI, or set `QUON_KCONFIG` to its executable path.
- **OVMF firmware** -- only needed for UEFI boot. If you are targeting BIOS or
  a non-UEFI boot protocol, you can skip this.

## Install Quon

Clone the repository and install the CLI:

```sh
git clone https://github.com/hxyulin/quon.git
cd quon
cargo install --path crates/quon
```

The repository's `rust-toolchain.toml` selects the nightly channel used
to develop Quon, so `cargo install` inside the clone uses it. Quon
itself builds on stable too.

The installed `quon` carries the sources that `quon.rs` scripts link
against, so you can delete or move the clone afterwards. Installing
straight from Git works too:

```sh
cargo install --git https://github.com/hxyulin/quon.git quon
```

Projects using the file-based configuration frontend also need:

```sh
cargo install --git https://github.com/hxyulin/quon.git quon-kconfig
```

Verify the installation:

```sh
quon --version
```

## Adding rust-src

If your toolchain does not already include `rust-src`, add it manually:

```sh
rustup component add rust-src
```

You can confirm it is present with:

```sh
rustup component list --installed | grep rust-src
```

## Optional: QEMU and OVMF

Install QEMU through your system package manager:

```sh
# Nix, including macOS with nix-darwin
nix shell nixpkgs#qemu

# Ubuntu / Debian
sudo apt install qemu-system-x86 qemu-system-aarch64

# Arch Linux
sudo pacman -S qemu-full
```

Quon checks for firmware shipped beside the QEMU executable, including the
Nix QEMU package. Otherwise install the distribution's `ovmf` or
`edk2-ovmf` package, or set `OVMF_CODE` and `OVMF_VARS` to your firmware
files. See [UEFI boot](../running/uefi-boot.md).
