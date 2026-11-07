//! `quon init`: write a `quon.rs` for an existing Cargo workspace.
//!
//! [`infer`] reads the workspace manifests, `.cargo/config.toml`,
//! `rust-toolchain.toml` and `limine.conf` into a [`Plan`], and
//! [`render`] turns the plan into the file. What the files do not say
//! becomes a `// TODO:` comment. Packages with unknown compilation targets
//! stay commented out while identifiable host packages can build.

use crate::cli::{Bootloader, InitArgs};
use anyhow::{Context, Result, bail};
use cargo_metadata::{MetadataCommand, Package};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Run `quon init` against the workspace at `root`.
pub fn run_at(root: &Path, args: &InitArgs) -> Result<()> {
    let out = root.join("quon.rs");
    if !args.dry_run && !args.force && out.exists() {
        bail!(
            "{} already exists; pass --force to overwrite it",
            out.display()
        );
    }
    let plan = infer(root, &Options::from(args))?;
    let text = render(&plan);
    if args.dry_run {
        print!("{text}");
        return Ok(());
    }
    std::fs::write(&out, &text).with_context(|| format!("failed to write {}", out.display()))?;
    let todos = text.matches("// TODO:").count();
    eprintln!("Wrote {}", out.strip_prefix(root).unwrap_or(&out).display());
    if todos > 0 {
        eprintln!("{todos} `// TODO:` comments name what quon init could not infer");
    }
    if plan
        .boot
        .as_ref()
        .is_some_and(|b| b.limine_version.is_some())
    {
        eprintln!(
            "The Limine hash is empty: the first build fails and prints it. \
             Check where the file came from, then pin it in quon.rs."
        );
    }
    Ok(())
}

/// The flags that steer inference.
#[derive(Debug, Default, Clone)]
pub struct Options {
    pub targets: Vec<String>,
    pub kernel: Option<String>,
    pub bootloader: Option<Bootloader>,
    pub limine: Option<String>,
}

impl From<&InitArgs> for Options {
    fn from(a: &InitArgs) -> Self {
        Self {
            targets: a.targets.clone(),
            kernel: a.kernel.clone(),
            bootloader: a.bootloader,
            limine: a.limine.clone(),
        }
    }
}

/// A target as `quon.rs` declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The triple, or the file stem of a `.json` spec.
    pub name: String,
    /// The `.json` spec path, relative to the project root.
    pub spec: Option<String>,
}

impl Target {
    fn parse(s: &str) -> Self {
        if s.ends_with(".json") {
            let name = Path::new(s)
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| s.to_string());
            Self {
                name,
                spec: Some(s.to_string()),
            }
        } else {
            Self {
                name: s.to_string(),
                spec: None,
            }
        }
    }

    fn arch(&self) -> &str {
        self.name.split('-').next().unwrap_or(&self.name)
    }

    /// The `quon.rs` call that declares the target.
    fn declare(&self) -> String {
        match &self.spec {
            Some(spec) => format!("Target::spec({:?}, {spec:?})", self.name),
            None => format!("Target::builtin({:?})", self.name),
        }
    }

    fn var(&self) -> String {
        ident(&self.name)
    }
}

/// Where the linker script comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkerScript {
    /// One path, from a `-T` rustflag or the only `*.ld` next to the
    /// kernel's `Cargo.toml`.
    Path(String),
    /// The kernel's build script passes `-T` itself.
    BuildScript,
    /// Several `*.ld` files next to the kernel's `Cargo.toml`.
    Ambiguous(Vec<String>),
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    pub package: String,
    /// The bin target, which `q.run` and the ESP name.
    pub bin: String,
    /// The package directory, relative to the project root.
    pub dir: String,
    pub linker_script: LinkerScript,
}

/// Why no kernel was picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoKernel {
    NoBins,
    SeveralBins(Vec<String>),
    SeveralTargets { package: String, bins: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boot {
    pub bootloader: Bootloader,
    /// The UEFI boot file for the target's architecture, such as
    /// `BOOTX64.EFI`.
    pub efi_file: String,
    pub limine_version: Option<String>,
    /// The Limine config file at the project root, if there is one.
    pub limine_conf: Option<String>,
    /// Where the ESP holds the kernel: the path the Limine config names,
    /// else `boot/kernel`.
    pub kernel_path: String,
}

/// Everything [`render`] needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub name: String,
    pub version: String,
    /// Default target of assigned packages. `None` keeps host packages on
    /// the host and leaves `unassigned` packages commented out.
    pub target: Option<Target>,
    /// Where `target` came from, for the comment over it.
    pub target_source: &'static str,
    /// Installed target components, which do not select a build target.
    pub installed_targets: Vec<Target>,
    /// Packages left undeclared until their compilation target is chosen.
    pub unassigned: Vec<String>,
    /// Host binaries alongside a selected firmware or kernel package.
    pub host_packages: Vec<String>,
    pub requested_bootloader: Bootloader,
    /// Unselected explicit targets, including an ambiguous Cargo target array.
    pub other_targets: Vec<Target>,
    pub kernel: Result<Kernel, NoKernel>,
    /// Workspace members other than proc macros and, for a cross
    /// build, the kernel.
    pub libraries: Vec<String>,
    /// Rustflags from `.cargo/config.toml` that Quon does not read.
    pub rustflags: Vec<String>,
    pub boot: Option<Boot>,
}

/// Read the workspace at `root` into a [`Plan`].
pub fn infer(root: &Path, opts: &Options) -> Result<Plan> {
    if !root.join("Cargo.toml").is_file() {
        bail!(
            "no Cargo.toml in {}; quon init needs an existing Cargo workspace",
            root.display()
        );
    }
    let root = std::fs::canonicalize(root)
        .with_context(|| format!("failed to locate workspace {}", root.display()))?;
    let metadata = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .current_dir(&root)
        .no_deps()
        .other_options(vec!["--offline".into()])
        .exec()
        .with_context(|| format!("failed to read Cargo metadata at {}", root.display()))?;
    if metadata.workspace_root.as_std_path() != root {
        bail!(
            "run quon init at the workspace root {}, not member directory {}",
            metadata.workspace_root,
            root.display()
        );
    }
    let root = metadata.workspace_root.as_std_path();
    let mut members: Vec<_> = metadata
        .packages
        .iter()
        .filter(|p| metadata.workspace_members.contains(&p.id))
        .collect();
    members.sort_by(|a, b| a.name.cmp(&b.name));
    let cargo_config = read_toml(&[root.join(".cargo/config.toml"), root.join(".cargo/config")])?;
    let toolchain = read_toml(&[
        root.join("rust-toolchain.toml"),
        root.join("rust-toolchain"),
    ])?;

    let bootloader = match (opts.bootloader, &opts.limine) {
        (None, Some(_)) => Bootloader::Limine,
        (Some(b), Some(_)) if b != Bootloader::Limine => {
            bail!("--limine needs --bootloader limine")
        }
        (b, _) => b.unwrap_or(Bootloader::None),
    };

    let (candidates, target_source) = if !opts.targets.is_empty() {
        (opts.targets.clone(), "--target")
    } else {
        (
            config_build_targets(cargo_config.as_ref()).unwrap_or_default(),
            ".cargo/config.toml",
        )
    };
    let targets: Vec<_> =
        candidates
            .iter()
            .map(|c| Target::parse(c))
            .fold(Vec::new(), |mut targets, t| {
                if !targets.contains(&t) {
                    targets.push(t);
                }
                targets
            });
    // A Cargo target array describes multiple builds. Only an explicit CLI
    // list gives init permission to select its first entry.
    let (target, other_targets) = if targets.len() == 1 || !opts.targets.is_empty() {
        (
            targets.first().cloned(),
            targets.into_iter().skip(1).collect(),
        )
    } else {
        (None, targets)
    };
    let target_source = if candidates.is_empty() {
        ""
    } else {
        target_source
    };
    let installed_targets = toolchain_targets(toolchain.as_ref())
        .unwrap_or_default()
        .into_iter()
        .map(|t| Target::parse(&t))
        .collect();
    let mut rustflags = match &target {
        Some(t) => config_rustflags(cargo_config.as_ref(), &t.name),
        None => Vec::new(),
    };
    let flag_script = take_linker_script_flag(&mut rustflags);

    let firmware: BTreeSet<_> = members
        .iter()
        .filter(|p| looks_bare_metal(p))
        .map(|p| p.name.to_string())
        .collect();
    let kernel = pick_kernel(&members, root, opts.kernel.as_deref(), flag_script)?;
    let unassigned: Vec<_> = if target.is_none() {
        members
            .iter()
            .filter(|p| !p.targets.iter().any(|t| t.is_proc_macro()))
            .filter(|p| {
                !other_targets.is_empty()
                    || firmware.contains(p.name.as_str())
                    || opts.kernel.as_deref() == Some(p.name.as_str())
                    || (bootloader != Bootloader::None
                        && kernel.as_ref().is_ok_and(|k| k.package == p.name.as_str()))
            })
            .map(|p| p.name.to_string())
            .collect()
    } else {
        Vec::new()
    };
    let host_packages: Vec<_> =
        if target.is_some() && (!firmware.is_empty() || opts.kernel.is_some()) {
            members
                .iter()
                .filter(|p| p.targets.iter().any(|t| t.is_bin()))
                .filter(|p| {
                    !firmware.contains(p.name.as_str())
                        && kernel
                            .as_ref()
                            .map_or(true, |k| k.package != p.name.as_str())
                })
                .map(|p| p.name.to_string())
                .collect()
        } else {
            Vec::new()
        };
    let kernel = if target.is_none() {
        let host: Vec<_> = members
            .iter()
            .copied()
            .filter(|p| !unassigned.contains(&p.name.to_string()))
            .collect();
        pick_kernel(&host, root, None, None)?
    } else {
        kernel
    };
    let libraries = members
        .iter()
        .filter(|p| !p.targets.iter().any(|t| t.is_proc_macro()))
        .filter(|p| {
            !unassigned.contains(&p.name.to_string())
                && !host_packages.contains(&p.name.to_string())
        })
        .filter(|p| {
            target.is_none()
                || kernel
                    .as_ref()
                    .map_or(true, |k| p.name.as_str() != k.package)
        })
        .map(|p| p.name.to_string())
        .collect();

    let boot = match (bootloader, target.as_ref()) {
        (Bootloader::None, _) | (_, None) => None,
        (b, Some(target)) => {
            if let Err(why) = &kernel {
                bail!(
                    "--bootloader {} needs a kernel, but {}; pass --kernel <package>",
                    if b == Bootloader::Limine {
                        "limine"
                    } else {
                        "uefi"
                    },
                    describe_no_kernel(why)
                );
            }
            let Some(efi_file) = efi_boot_file(target.arch()) else {
                bail!(
                    "no UEFI boot file name is known for the `{}` architecture of {}",
                    target.arch(),
                    target.name
                );
            };
            let (limine_conf, kernel_path) = if b == Bootloader::Limine {
                limine_config(root)?
            } else {
                (None, String::new())
            };
            Some(Boot {
                bootloader: b,
                efi_file: efi_file.to_string(),
                limine_version: opts.limine.clone(),
                limine_conf,
                kernel_path: if kernel_path.is_empty() {
                    "boot/kernel".to_string()
                } else {
                    kernel_path
                },
            })
        }
    };

    Ok(Plan {
        name: project_name(root),
        version: project_version(root)?,
        target,
        target_source,
        installed_targets,
        unassigned,
        host_packages,
        requested_bootloader: bootloader,
        other_targets,
        kernel,
        libraries,
        rustflags,
        boot,
    })
}

/// Whether a member with a bin target looks like a kernel: a `*.ld`
/// file next to its manifest, or a `#![no_main]` or `#![no_std]` bin.
/// Without one, a workspace with no target is built for the host.
fn looks_bare_metal(pkg: &Package) -> bool {
    let bins: Vec<_> = pkg.targets.iter().filter(|t| t.is_bin()).collect();
    if bins.is_empty() {
        return false;
    }
    let dir = pkg
        .manifest_path
        .parent()
        .expect("Cargo manifest has a parent");
    let has_script = std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "ld") || e.file_name() == "memory.x")
    });
    has_script
        || bins.iter().any(|bin| {
            let text = std::fs::read_to_string(&bin.src_path).unwrap_or_default();
            text.contains("#![no_main]") || text.contains("#![no_std]")
        })
}

fn read_toml(paths: &[PathBuf]) -> Result<Option<toml::Table>> {
    for p in paths {
        if p.is_file() {
            let text = std::fs::read_to_string(p)
                .with_context(|| format!("failed to read {}", p.display()))?;
            let table = text
                .parse::<toml::Table>()
                .with_context(|| format!("failed to parse {}", p.display()))?;
            return Ok(Some(table));
        }
    }
    Ok(None)
}

/// `build.target` from `.cargo/config.toml`: a string or an array.
fn config_build_targets(config: Option<&toml::Table>) -> Option<Vec<String>> {
    let v = config?.get("build")?.get("target")?;
    let list = string_or_array(v);
    (!list.is_empty()).then_some(list)
}

fn toolchain_targets(toolchain: Option<&toml::Table>) -> Option<Vec<String>> {
    let v = toolchain?.get("toolchain")?.get("targets")?;
    let list = string_or_array(v);
    (!list.is_empty()).then_some(list)
}

fn string_or_array(v: &toml::Value) -> Vec<String> {
    match v {
        toml::Value::String(s) => vec![s.clone()],
        toml::Value::Array(a) => a
            .iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// `build.rustflags` and `target.<target>.rustflags`, split into flags.
/// `-C opt` pairs are joined into `-Copt`.
fn config_rustflags(config: Option<&toml::Table>, target: &str) -> Vec<String> {
    let Some(config) = config else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    for v in [
        config.get("build").and_then(|b| b.get("rustflags")),
        config
            .get("target")
            .and_then(|t| t.get(target))
            .and_then(|t| t.get("rustflags")),
    ]
    .into_iter()
    .flatten()
    {
        match v {
            toml::Value::String(s) => raw.extend(s.split_whitespace().map(str::to_string)),
            other => raw.extend(string_or_array(other)),
        }
    }
    let mut flags = Vec::new();
    let mut it = raw.into_iter();
    while let Some(f) = it.next() {
        if f == "-C" {
            if let Some(next) = it.next() {
                flags.push(format!("-C{next}"));
            }
        } else {
            flags.push(f);
        }
    }
    flags
}

/// Remove a `-Clink-arg=-T<path>` flag and return its path.
fn take_linker_script_flag(flags: &mut Vec<String>) -> Option<String> {
    let i = flags.iter().position(|f| linker_script_of(f).is_some())?;
    let flag = flags.remove(i);
    linker_script_of(&flag).map(str::to_string)
}

fn linker_script_of(flag: &str) -> Option<&str> {
    let arg = flag
        .strip_prefix("-Clink-arg=")
        .or_else(|| flag.strip_prefix("-Clink-args="))?;
    let path = arg.strip_prefix("-T")?;
    (!path.is_empty()).then_some(path)
}

fn pick_kernel(
    members: &[&Package],
    root: &Path,
    requested: Option<&str>,
    flag_script: Option<String>,
) -> Result<std::result::Result<Kernel, NoKernel>> {
    let with_bins: Vec<_> = members
        .iter()
        .copied()
        .filter(|p| p.targets.iter().any(|t| t.is_bin()))
        .collect();
    let firmware: Vec<_> = with_bins
        .iter()
        .copied()
        .filter(|p| looks_bare_metal(p))
        .collect();
    let candidates = if firmware.is_empty() {
        &with_bins
    } else {
        &firmware
    };
    let pkg = match requested {
        Some(name) => {
            let pkg = members
                .iter()
                .find(|p| p.name.as_str() == name)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "--kernel {name}: no workspace member is named `{name}`; members: {}",
                        names(members.iter().map(|p| p.name.as_str()))
                    )
                })?;
            if !pkg.targets.iter().any(|t| t.is_bin()) {
                bail!(
                    "--kernel {name}: `{name}` has no bin target; packages with one: {}",
                    names(with_bins.iter().map(|p| p.name.as_str()))
                );
            }
            *pkg
        }
        None => match candidates.as_slice() {
            [] => return Ok(Err(NoKernel::NoBins)),
            [one] => *one,
            several => {
                return Ok(Err(NoKernel::SeveralBins(
                    several.iter().map(|p| p.name.to_string()).collect(),
                )));
            }
        },
    };
    let bins: Vec<_> = pkg.targets.iter().filter(|t| t.is_bin()).collect();
    let bin = match bins.as_slice() {
        [one] => one.name.clone(),
        _ => match bins
            .iter()
            .find(|b| pkg.default_run.as_deref() == Some(b.name.as_str()))
            .or_else(|| bins.iter().find(|b| b.name == pkg.name.as_str()))
        {
            Some(bin) => bin.name.clone(),
            None => {
                return Ok(Err(NoKernel::SeveralTargets {
                    package: pkg.name.to_string(),
                    bins: bins.iter().map(|b| b.name.clone()).collect(),
                }));
            }
        },
    };
    let manifest_dir = pkg
        .manifest_path
        .parent()
        .expect("Cargo manifest has a parent")
        .as_std_path();
    let dir = relative(root, manifest_dir);
    let script = pkg
        .targets
        .iter()
        .find(|t| t.is_custom_build())
        .map(|t| t.src_path.as_std_path());
    let linker_script = match flag_script {
        Some(p) => LinkerScript::Path(p),
        None => find_linker_script(manifest_dir, script, &dir)?,
    };
    Ok(Ok(Kernel {
        package: pkg.name.to_string(),
        bin,
        dir,
        linker_script,
    }))
}

fn find_linker_script(
    pkg_dir: &Path,
    build_script: Option<&Path>,
    rel_dir: &str,
) -> Result<LinkerScript> {
    if let Some(script) = build_script {
        let text = std::fs::read_to_string(pkg_dir.join(script)).unwrap_or_default();
        if text.contains("link-arg") && text.contains("-T") {
            return Ok(LinkerScript::BuildScript);
        }
    }
    let mut found = Vec::new();
    for entry in std::fs::read_dir(pkg_dir)
        .with_context(|| format!("failed to read {}", pkg_dir.display()))?
    {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|e| e == "ld") {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            found.push(join_rel(rel_dir, &file));
        }
    }
    found.sort();
    Ok(match found.len() {
        0 => LinkerScript::None,
        1 => LinkerScript::Path(found.remove(0)),
        _ => LinkerScript::Ambiguous(found),
    })
}

/// The Limine config file at the project root and the kernel path its
/// first entry names, without the `boot():/` prefix.
fn limine_config(root: &Path) -> Result<(Option<String>, String)> {
    for name in ["limine.conf", "limine.cfg"] {
        let path = root.join(name);
        if !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        return Ok((Some(name.to_string()), limine_kernel_path(&text)));
    }
    Ok((None, String::new()))
}

/// The kernel path from `path: boot():/<p>` (Limine 8 and later) or
/// `KERNEL_PATH=boot:///<p>` (Limine 7). Empty when there is none.
fn limine_kernel_path(text: &str) -> String {
    for line in text.lines() {
        let line = line.trim();
        let value = match line.split_once(':') {
            Some((key, value))
                if matches!(
                    key.trim().to_ascii_lowercase().as_str(),
                    "path" | "kernel_path"
                ) =>
            {
                value.trim()
            }
            _ => match line.split_once('=') {
                Some((key, value)) if key.trim().eq_ignore_ascii_case("KERNEL_PATH") => {
                    value.trim()
                }
                _ => continue,
            },
        };
        for prefix in ["boot():/", "boot:///"] {
            if let Some(p) = value.strip_prefix(prefix) {
                return p.trim_start_matches('/').to_string();
            }
        }
    }
    String::new()
}

fn efi_boot_file(arch: &str) -> Option<&'static str> {
    Some(match arch {
        "x86_64" => "BOOTX64.EFI",
        "i386" | "i586" | "i686" => "BOOTIA32.EFI",
        "aarch64" => "BOOTAA64.EFI",
        "riscv64" | "riscv64gc" | "riscv64imac" => "BOOTRISCV64.EFI",
        _ => return None,
    })
}

/// QEMU program and machine for the architecture.
fn qemu_for(arch: &str) -> Option<(&'static str, &'static str)> {
    Some(match arch {
        "x86_64" => ("qemu-system-x86_64", "q35"),
        "i386" | "i586" | "i686" => ("qemu-system-i386", "q35"),
        "aarch64" => ("qemu-system-aarch64", "virt"),
        "riscv64" | "riscv64gc" | "riscv64imac" => ("qemu-system-riscv64", "virt"),
        _ => return None,
    })
}

fn project_name(root: &Path) -> String {
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "kernel".to_string())
}

/// `workspace.package.version`, else the root package's literal
/// version, else `0.1.0`.
fn project_version(root: &Path) -> Result<String> {
    let manifest = read_toml(&[root.join("Cargo.toml")])?.unwrap_or_default();
    let ws = manifest
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str());
    let pkg = manifest
        .get("package")
        .and_then(|p| p.get("version"))
        .and_then(|v| v.as_str());
    Ok(ws.or(pkg).unwrap_or("0.1.0").to_string())
}

fn relative(root: &Path, dir: &Path) -> String {
    let rel = dir.strip_prefix(root).unwrap_or(dir);
    rel.to_string_lossy().replace('\\', "/")
}

fn join_rel(dir: &str, file: &str) -> String {
    if dir.is_empty() {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

fn names<'a>(it: impl Iterator<Item = &'a str>) -> String {
    let v: Vec<_> = it.map(|n| format!("`{n}`")).collect();
    if v.is_empty() {
        "none".to_string()
    } else {
        v.join(", ")
    }
}

fn describe_no_kernel(why: &NoKernel) -> String {
    match why {
        NoKernel::SeveralTargets { package, bins } => format!(
            "package `{package}` has several bin targets ({})",
            names(bins.iter().map(String::as_str))
        ),
        NoKernel::NoBins => "no workspace member has a bin target".to_string(),
        NoKernel::SeveralBins(p) => format!(
            "several members have bin targets ({})",
            names(p.iter().map(String::as_str))
        ),
    }
}

/// A Rust identifier from a target name.
fn ident(name: &str) -> String {
    let mut s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        s.insert(0, '_');
    }
    s
}

/// Render the plan as a `quon.rs`.
pub fn render(plan: &Plan) -> String {
    if plan.boot.is_none() {
        return render_build(plan);
    }
    let t = plan
        .target
        .as_ref()
        .expect("a planned boot has a selected target");
    let mut o = String::new();

    let run_line = match plan.boot.as_ref().map(|b| b.bootloader) {
        Some(Bootloader::Limine) => {
            "//     quon run       boot the kernel under QEMU through UEFI and Limine\n"
        }
        Some(Bootloader::Uefi) => "//     quon run       boot the kernel under QEMU through UEFI\n",
        _ => "",
    };
    let _ = write!(
        o,
        "// Quon build for {name}, written by `quon init`.\n\
         //\n\
         //     quon build     build declared packages\n\
         //     quon build -r  build declared packages with the release profile\n\
         //     quon clippy    lint every crate\n\
         {run_line}\
         \n\
         use quon_config::prelude::*;\n\n",
        name = plan.name
    );

    let (list_name, list_doc) = match plan.kernel {
        Ok(_) => (
            "LIBRARIES",
            "Workspace library crates. The kernel package is declared on its own.",
        ),
        Err(_) => ("PACKAGES", "Workspace packages."),
    };
    if !plan.libraries.is_empty() {
        let quoted: Vec<_> = plan.libraries.iter().map(|n| format!("{n:?}")).collect();
        let _ = writeln!(
            o,
            "/// {list_doc}\nconst {list_name}: &[&str] = &[{}];\n",
            quoted.join(", ")
        );
    }

    o.push_str("pub fn config(q: &mut Quon) -> Result<()> {\n");
    let _ = writeln!(o, "    q.project({:?}, {:?});", plan.name, plan.version);
    o.push_str("    q.cargo_workspace(\".\");\n");
    let _ = writeln!(o, "    q.default_target(&{});\n", t.declare());

    match &plan.kernel {
        Ok(k) => render_program(&mut o, plan, t, k, "kernel"),
        Err(why) => {
            comment(
                &mut o,
                &format!(
                    "TODO: {}. Move the kernel's package out of PACKAGES and declare it on \
                     its own, so `quon run` boots its bin:",
                    capitalize(&describe_no_kernel(why))
                ),
            );
            o.push_str(
                "    //     let kernel = q.add(Package::new(\"<package>\"));\n\
                 \x20   //     q.run(&kernel);\n\n",
            );
        }
    }

    if !plan.libraries.is_empty() {
        comment(
            &mut o,
            &format!(
                "TODO: move a package that does not build for {} out of {list_name}.",
                t.name
            ),
        );
        let _ = writeln!(
            o,
            "    for &name in {list_name} {{\n\
             \x20       q.add(Package::new(name));\n\
             \x20   }}\n"
        );
    }

    render_target_hints(&mut o, plan);
    render_host_packages(&mut o, plan);
    if let Some(boot) = &plan.boot {
        render_esp(&mut o, boot);
        render_qemu(&mut o, t.arch());
    }
    o.push('\n');

    o.push_str("    Ok(())\n}\n");
    o
}

/// The kernel package, as `let kernel`, with the comments on what the
/// workspace files say about its linker script and rustflags.
fn render_program(o: &mut String, plan: &Plan, t: &Target, k: &Kernel, binding: &str) {
    let static_reloc = plan.boot.as_ref().map(|b| b.bootloader) == Some(Bootloader::Limine)
        && t.name == "x86_64-unknown-none";
    if !plan.rustflags.is_empty() {
        let _ = writeln!(
            o,
            "    // TODO: .cargo/config.toml passes these rustflags, which Quon does not\n\
             \x20   // read. Add the ones the binary needs to the binary package:"
        );
        for f in &plan.rustflags {
            let _ = writeln!(o, "    //     .rustc_flag({f:?})");
        }
    }
    match &k.linker_script {
        LinkerScript::Path(_) => {}
        LinkerScript::BuildScript => {
            o.push_str("    // The binary's build script passes the linker script.\n");
        }
        LinkerScript::None => {
            let _ = writeln!(
                o,
                "    // TODO: if the binary needs a linker script, add it to the binary package:\n\
                 \x20   //     .linker_script({:?})",
                join_rel(&k.dir, "<name>.ld")
            );
        }
        LinkerScript::Ambiguous(paths) => {
            let _ = writeln!(
                o,
                "    // TODO: {} holds several linker scripts. Add the binary's to the\n\
                 \x20   // binary package, one of:",
                if k.dir.is_empty() { "." } else { &k.dir }
            );
            for p in paths {
                let _ = writeln!(o, "    //     .linker_script({p:?})");
            }
        }
    }
    if static_reloc {
        o.push_str(
            "    // x86_64-unknown-none links a position-independent executable by\n\
             \x20   // default. Limine loads one only with a PT_DYNAMIC segment, so link a\n\
             \x20   // plain executable at the address the linker script sets.\n",
        );
    }

    let mut settings = Vec::new();
    if let LinkerScript::Path(p) = &k.linker_script {
        settings.push(format!(".linker_script({p:?})"));
    }
    if static_reloc {
        settings.push(".rustc_flag(\"-Crelocation-model=static\")".to_string());
    }
    // `q.add` returns the bin named after the package; another bin is
    // reached through the handle.
    let bin = if k.bin == k.package {
        String::new()
    } else {
        format!(".bin({:?})", k.bin)
    };
    let package = format!("Package::new({:?})", k.package);
    if settings.is_empty() {
        let _ = writeln!(o, "    let {binding} = q.add({package}){bin};\n");
    } else {
        let _ = writeln!(
            o,
            "    let {binding} = q.add(\n        {package}\n            {},\n    ){bin};\n",
            settings.join("\n            ")
        );
    }
}

/// Ordinary builds leave their runner unspecified. Targetless firmware
/// declarations remain comments while identifiable host packages build.
fn render_build(plan: &Plan) -> String {
    let mut o = String::new();
    let run_line = match &plan.kernel {
        Ok(k) if plan.target.is_none() => {
            format!("//     quon run       build and run {}\n", k.bin)
        }
        _ => String::new(),
    };
    let target_note = if plan.target.is_some() {
        "// Set a runner on the runnable package to use `quon run`."
    } else {
        "// Packages below build for the host. Choose other targets with --target."
    };
    let test_line = if (plan.target.is_none() && !plan.libraries.is_empty())
        || !plan.host_packages.is_empty()
    {
        "//     quon test      run the host unit tests, integration tests and doctests\n"
    } else {
        ""
    };
    let _ = write!(
        o,
        "// Quon build for {name}, written by `quon init`.\n\
         //\n\
         //     quon build     build declared packages\n\
         //     quon build -r  build declared packages with the release profile\n\
         {run_line}\
         {test_line}\
         //\n\
         {target_note}\n\
         \n\
         use quon_config::prelude::*;\n\n",
        name = plan.name
    );
    // The package `quon run` runs is declared on its own, for its
    // handle; the rest are declared in a loop.
    let run = plan.kernel.as_ref().ok();
    let packages: Vec<_> = plan
        .libraries
        .iter()
        .filter(|n| run.is_none_or(|k| **n != k.package))
        .map(|n| format!("{n:?}"))
        .collect();
    if !packages.is_empty() {
        let doc = match run {
            Some(k) => format!("Workspace packages other than `{}`.", k.package),
            None => "Workspace packages.".to_string(),
        };
        let _ = writeln!(
            o,
            "/// {doc}\nconst PACKAGES: &[&str] = &[{}];\n",
            packages.join(", ")
        );
    }
    o.push_str("pub fn config(q: &mut Quon) -> Result<()> {\n");
    let _ = writeln!(o, "    q.project({:?}, {:?});", plan.name, plan.version);
    o.push_str("    q.cargo_workspace(\".\");\n\n");
    if let Some(target) = &plan.target {
        let _ = writeln!(o, "    q.default_target(&{});\n", target.declare());
    }
    render_target_hints(&mut o, plan);

    match (&plan.kernel, run) {
        (_, Some(k)) => {
            let bin = if k.bin == k.package {
                String::new()
            } else {
                format!(".bin({:?})", k.bin)
            };
            if let Some(target) = &plan.target {
                render_program(&mut o, plan, target, k, "app");
                comment(
                    &mut o,
                    "TODO: choose a runner for this target and pass it to q.run(&app).",
                );
                o.push_str("    q.run(&app);\n");
            } else {
                let _ = writeln!(
                    o,
                    "    let app = q.add(Package::new({:?})){bin};\n    q.run(&app);",
                    k.package
                );
            }
        }
        (Err(why @ (NoKernel::SeveralBins(_) | NoKernel::SeveralTargets { .. })), None) => {
            comment(
                &mut o,
                &format!(
                    "TODO: {}. Move the package of the bin `quon run` runs out of \
                     PACKAGES and declare it on its own:",
                    capitalize(&describe_no_kernel(why))
                ),
            );
            if matches!(why, NoKernel::SeveralTargets { .. }) {
                comment(
                    &mut o,
                    "TODO: select a binary with q.add(Package::new(\"<package>\")).bin(\"<binary>\").",
                );
            }
            o.push_str(
                "    //     let app = q.add(Package::new(\"<package>\"));\n\
                 \x20   //     q.run(&app);\n\
                 \x20   //     q.host_tests().package(\"<package>\");\n",
            );
        }
        _ => {}
    }
    if !packages.is_empty() {
        o.push_str(
            "    for &name in PACKAGES {\n\
             \x20       q.add(Package::new(name));\n\
             \x20   }\n",
        );
    }

    if plan.target.is_none() {
        let mut tests = String::from("    q.host_tests()");
        if let Some(k) = run {
            let _ = write!(tests, ".package({:?})", k.package);
        }
        if !packages.is_empty() {
            tests.push_str(".packages(PACKAGES)");
        }
        if run.is_some() || !packages.is_empty() {
            let _ = writeln!(o, "{tests};\n");
        }
    }
    render_host_packages(&mut o, plan);
    o.push_str("    Ok(())\n}\n");
    o
}

/// Keep target availability separate from package and runner assignments.
fn render_target_hints(o: &mut String, plan: &Plan) {
    if !plan.installed_targets.is_empty() {
        comment(
            o,
            &format!(
                "rust-toolchain.toml installs {}. Installed targets do not select a package's build target.",
                names(plan.installed_targets.iter().map(|t| t.name.as_str()))
            ),
        );
    }
    if !plan.other_targets.is_empty() {
        comment(
            o,
            &format!(
                "TODO: {} names {}. Select a build target with --target, or assign targets to individual packages in quon.rs.",
                plan.target_source,
                names(plan.other_targets.iter().map(|t| t.name.as_str()))
            ),
        );
        for target in &plan.other_targets {
            let _ = writeln!(o, "    // let {} = {};", target.var(), target.declare());
        }
    }
    if !plan.unassigned.is_empty() {
        comment(
            o,
            "TODO: choose compilation targets for these packages. Rerun init with --target <triple>, or uncomment their declarations with the appropriate targets:",
        );
        for name in &plan.unassigned {
            let _ = writeln!(
                o,
                "    // q.add(Package::new({name:?}).target(&Target::builtin(\"<target>\")));"
            );
        }
    }
    if plan.requested_bootloader != Bootloader::None && plan.boot.is_none() {
        let loader = if plan.requested_bootloader == Bootloader::Limine {
            "limine"
        } else {
            "uefi"
        };
        comment(
            o,
            &format!(
                "TODO: choose the boot target, then rerun quon init --force --target <triple> --bootloader {loader} to generate the boot setup."
            ),
        );
    }
}

fn render_host_packages(o: &mut String, plan: &Plan) {
    if plan.host_packages.is_empty() {
        return;
    }
    let packages = plan
        .host_packages
        .iter()
        .map(|n| format!("{n:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    let _ = writeln!(
        o,
        "    for name in [{packages}] {{\n        q.add(Package::new(name).target(&Target::host()));\n    }}\n    q.host_tests().packages([{packages}]);\n"
    );
}

fn render_esp(o: &mut String, boot: &Boot) {
    let efi = &boot.efi_file;
    match boot.bootloader {
        Bootloader::Uefi => {
            let _ = writeln!(
                o,
                "    // UEFI firmware starts EFI/BOOT/{efi}.\n\
                 \x20   q.add(Esp::new(\"default\").add(&kernel, \"EFI/BOOT/{efi}\"));\n"
            );
        }
        Bootloader::Limine => {
            let limine_line = |version: &str| {
                format!("let limine = q.add(Download::limine({version:?}, {efi:?}, \"\"));")
            };
            let download = format!(".add(&limine, \"EFI/BOOT/{efi}\")");
            match &boot.limine_version {
                Some(v) => {
                    let _ = writeln!(
                        o,
                        "    // To upgrade Limine, change the version and the hash. An empty hash\n\
                         \x20   // makes the build fail and print the hash of the file it fetched.\n\
                         \x20   // Check where the file came from before you pin it.\n\
                         \x20   {}\n",
                        limine_line(v)
                    );
                }
                None => {
                    let _ = writeln!(
                        o,
                        "    // TODO: pin a Limine release. Uncomment this line and the\n\
                         \x20   // `.add(&limine, ..)` line below, and set the version. The first\n\
                         \x20   // build fails and prints the hash to fill in.\n\
                         \x20   // {}\n",
                        limine_line("<version>")
                    );
                }
            }
            let conf = boot.limine_conf.as_deref();
            let _ = writeln!(
                o,
                "    // UEFI firmware starts EFI/BOOT/{efi}. Limine reads {} from\n\
                 \x20   // the ESP root, and it names {}.",
                conf.unwrap_or("limine.conf"),
                boot.kernel_path
            );
            if conf.is_none() {
                let _ = writeln!(
                    o,
                    "    // TODO: write limine.conf next to this file, with an entry whose path\n\
                     \x20   // is boot():/{}, and uncomment the limine.conf line.",
                    boot.kernel_path
                );
            }
            o.push_str("    q.add(\n        Esp::new(\"default\")\n");
            if boot.limine_version.is_some() {
                let _ = writeln!(o, "            {download}");
            } else {
                let _ = writeln!(o, "            // {download}");
            }
            match conf {
                Some(c) => {
                    let _ = writeln!(o, "            .add({c:?}, {c:?})");
                }
                None => o.push_str("            // .add(\"limine.conf\", \"limine.conf\")\n"),
            }
            let _ = writeln!(
                o,
                "            .add(&kernel, {:?}),\n    );\n",
                boot.kernel_path
            );
        }
        Bootloader::None => {}
    }
}

/// The QEMU runner and the run entry that uses it.
fn render_qemu(o: &mut String, arch: &str) {
    let Some((program, machine)) = qemu_for(arch) else {
        let _ = writeln!(
            o,
            "    // TODO: no QEMU machine is known for `{arch}`. Declare QEMU to use\n\
             \x20   // `quon run`, and add `.runner(&qemu)` to `q.run(&kernel)`:\n\
             \x20   // let qemu = q.add(Qemu::new(\"qemu-system-<arch>\").machine(\"<machine>\").boot(BootMode::Uefi));\n\
             \x20   q.run(&kernel);"
        );
        return;
    };
    if program == "qemu-system-x86_64" || program == "qemu-system-i386" {
        o.push_str(
            "    // TODO: if the kernel exits QEMU through isa-debug-exit, add the device and\n\
             \x20   // the status QEMU then exits with, (<value> << 1) | 1, to the runner:\n\
             \x20   //     .args([\"-device\", \"isa-debug-exit,iobase=0xf4,iosize=0x04\"])\n\
             \x20   //     .success_exit_code(<status>)\n",
        );
    }
    let _ = writeln!(
        o,
        "    let qemu = q.add(\n\
         \x20       Qemu::new({program:?})\n\
         \x20           .machine({machine:?})\n\
         \x20           .memory_mb(256)\n\
         \x20           .cores(1)\n\
         \x20           .serial(Serial::Stdio)\n\
         \x20           .boot(BootMode::Uefi),\n\
         \x20   );\n\
         \x20   q.run(&kernel).runner(&qemu);"
    );
}

/// Write `text` as `//` comment lines indented by four spaces, wrapped
/// at 80 columns.
fn comment(o: &mut String, text: &str) {
    const PREFIX: &str = "    //";
    let mut line = String::from(PREFIX);
    for word in text.split_whitespace() {
        if line.len() > PREFIX.len() && line.len() + 1 + word.len() > 80 {
            o.push_str(&line);
            o.push('\n');
            line = String::from(PREFIX);
        }
        line.push(' ');
        line.push_str(word);
    }
    o.push_str(&line);
    o.push('\n');
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn infer(root: &Path, options: &Options) -> Result<Plan> {
        // Fixture toolchain files describe inference inputs, not requests to
        // install targets. Keep nested Cargo on the toolchain running tests.
        static TOOLCHAIN: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            quon_core::RustcInfo::probe()
                .expect("probe the test toolchain")
                .sysroot
                .to_string_lossy()
                .into_owned()
        });
        temp_env::with_var("RUSTUP_TOOLCHAIN", Some(TOOLCHAIN.as_str()), || {
            super::infer(root, options)
        })
    }

    /// Write `files` (path, contents) under a fresh tempdir.
    fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().expect("tempdir");
        for (path, text) in files {
            let p = tmp.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        tmp
    }

    const ROOT: &str = "[workspace]\nresolver = \"2\"\nmembers = [\"crates/*\"]\n\n\
                        [workspace.package]\nversion = \"0.3.0\"\nedition = \"2024\"\n";
    const KERNEL: &str = "[package]\nname = \"kernel\"\nversion.workspace = true\n\
                          edition.workspace = true\n";
    const LIB: &str = "[package]\nname = \"util\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";

    /// A kernel package with `src/main.rs`, a linker script next to its
    /// manifest, and one library.
    fn kernel_workspace(extra: &[(&str, &str)]) -> tempfile::TempDir {
        let mut files = vec![
            ("Cargo.toml", ROOT),
            (
                ".cargo/config.toml",
                "[build]\ntarget='x86_64-unknown-none'\n",
            ),
            ("crates/kernel/Cargo.toml", KERNEL),
            ("crates/kernel/src/main.rs", "fn main() {}\n"),
            ("crates/kernel/kernel.ld", "ENTRY(_start)\n"),
            ("crates/util/Cargo.toml", LIB),
            ("crates/util/src/lib.rs", ""),
        ];
        files.extend_from_slice(extra);
        workspace(&files)
    }

    fn opts() -> Options {
        Options::default()
    }

    #[test]
    fn infers_kernel_linker_script_version_and_libraries() {
        let ws = kernel_workspace(&[(
            "rust-toolchain.toml",
            "[toolchain]\nchannel = \"nightly\"\ntargets = [\"x86_64-unknown-none\"]\n",
        )]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.version, "0.3.0");
        assert_eq!(plan.target, Some(Target::parse("x86_64-unknown-none")));
        assert_eq!(plan.target_source, ".cargo/config.toml");
        let k = plan.kernel.as_ref().unwrap();
        assert_eq!((k.package.as_str(), k.bin.as_str()), ("kernel", "kernel"));
        assert_eq!(
            k.linker_script,
            LinkerScript::Path("crates/kernel/kernel.ld".into())
        );
        assert_eq!(plan.libraries, ["util"]);
        assert_eq!(plan.boot, None);
        assert_eq!(plan.name, project_name(ws.path()));
    }

    #[test]
    fn cargo_config_target_wins_over_toolchain_and_reads_json_specs() {
        let ws = kernel_workspace(&[
            (
                "rust-toolchain.toml",
                "[toolchain]\ntargets = [\"aarch64-unknown-none\"]\n",
            ),
            (
                ".cargo/config.toml",
                "[build]\ntarget = \"targets/x86_64-myos.json\"\n",
            ),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target_source, ".cargo/config.toml");
        assert_eq!(plan.target.as_ref().unwrap().name, "x86_64-myos");
        assert_eq!(
            plan.target.as_ref().unwrap().spec.as_deref(),
            Some("targets/x86_64-myos.json")
        );
        assert!(plan.other_targets.is_empty());
        assert!(render(&plan).contains(
            "q.default_target(&Target::spec(\"x86_64-myos\", \"targets/x86_64-myos.json\"));"
        ));
    }

    #[test]
    fn target_flags_override_inference_and_keep_their_order() {
        let ws = kernel_workspace(&[(
            "rust-toolchain.toml",
            "[toolchain]\ntargets = [\"x86_64-unknown-none\"]\n",
        )]);
        let o = Options {
            targets: vec!["x86_64-unknown-uefi".into(), "aarch64-unknown-none".into()],
            ..opts()
        };
        let plan = infer(ws.path(), &o).unwrap();
        assert_eq!(plan.target_source, "--target");
        assert_eq!(plan.target.as_ref().unwrap().name, "x86_64-unknown-uefi");
        assert_eq!(plan.other_targets, [Target::parse("aarch64-unknown-none")]);
    }

    #[test]
    fn a_cargo_target_array_requires_a_selection() {
        let ws = kernel_workspace(&[(
            ".cargo/config.toml",
            "[build]\ntarget=['x86_64-unknown-uefi', 'x86_64-unknown-none']\n",
        )]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None);
        assert_eq!(plan.other_targets.len(), 2);
        assert!(plan.libraries.is_empty());
        let text = render(&plan);
        assert!(text.contains("TODO:"), "{text}");
        assert!(!text.contains("    q.default_target("), "{text}");
        let o = Options {
            targets: vec!["x86_64-unknown-uefi".into()],
            bootloader: Some(Bootloader::Uefi),
            ..opts()
        };
        let plan = infer(ws.path(), &o).unwrap();
        assert_eq!(plan.boot.as_ref().unwrap().efi_file, "BOOTX64.EFI");
        assert!(
            render(&plan)
                .contains("q.add(Esp::new(\"default\").add(&kernel, \"EFI/BOOT/BOOTX64.EFI\"));")
        );
    }

    #[test]
    fn no_target_anywhere_leaves_a_todo() {
        let ws = kernel_workspace(&[(".cargo/config.toml", "")]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None);
        assert_eq!(plan.unassigned, ["kernel"]);
        let text = render(&plan);
        assert!(text.contains("TODO: choose compilation targets"), "{text}");
        assert!(!text.contains("x86_64-unknown-none"), "{text}");
    }

    #[test]
    fn linker_script_flag_in_cargo_config_wins_and_other_flags_become_a_todo() {
        let ws = kernel_workspace(&[(
            ".cargo/config.toml",
            "[build]\ntarget = \"x86_64-unknown-none\"\n\n\
             [target.x86_64-unknown-none]\n\
             rustflags = [\"-C\", \"link-arg=-Tlink/kernel.ld\", \"-Cforce-frame-pointers=yes\"]\n",
        )]);
        let plan = infer(ws.path(), &opts()).unwrap();
        let k = plan.kernel.as_ref().unwrap();
        assert_eq!(k.linker_script, LinkerScript::Path("link/kernel.ld".into()));
        assert_eq!(plan.rustflags, ["-Cforce-frame-pointers=yes"]);
        let text = render(&plan);
        assert!(
            text.contains(".linker_script(\"link/kernel.ld\")"),
            "{text}"
        );
        assert!(
            text.contains("//     .rustc_flag(\"-Cforce-frame-pointers=yes\")"),
            "{text}"
        );
    }

    #[test]
    fn linker_script_from_build_script_is_not_repeated() {
        let ws = kernel_workspace(&[(
            "crates/kernel/build.rs",
            "fn main() { println!(\"cargo:rustc-link-arg=-Tcrates/kernel/kernel.ld\"); }\n",
        )]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(
            plan.kernel.as_ref().unwrap().linker_script,
            LinkerScript::BuildScript
        );
        assert!(!render(&plan).contains(".linker_script("));
    }

    #[test]
    fn several_or_no_linker_scripts_leave_a_todo() {
        let ws = kernel_workspace(&[("crates/kernel/other.ld", "")]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(
            plan.kernel.as_ref().unwrap().linker_script,
            LinkerScript::Ambiguous(vec![
                "crates/kernel/kernel.ld".into(),
                "crates/kernel/other.ld".into()
            ])
        );
        let text = render(&plan);
        assert!(text.contains("//     .linker_script(\"crates/kernel/other.ld\")"));

        let ws = workspace(&[
            ("Cargo.toml", ROOT),
            ("crates/kernel/Cargo.toml", KERNEL),
            ("crates/kernel/src/main.rs", "#![no_main]\n"),
            (
                ".cargo/config.toml",
                "[build]\ntarget='x86_64-unknown-none'\n",
            ),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(
            plan.kernel.as_ref().unwrap().linker_script,
            LinkerScript::None
        );
        assert!(render(&plan).contains("//     .linker_script(\"crates/kernel/<name>.ld\")"));
    }

    #[test]
    fn several_bin_packages_leave_the_kernel_to_a_todo() {
        let ws = kernel_workspace(&[
            (
                "crates/tool/Cargo.toml",
                "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/tool/src/main.rs", "#![no_main]\n"),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(
            plan.kernel,
            Err(NoKernel::SeveralBins(vec!["kernel".into(), "tool".into()]))
        );
        assert_eq!(plan.libraries, ["kernel", "tool", "util"]);
        let text = render(&plan);
        assert!(text.contains("//     q.run(&app);"), "{text}");
        assert!(!text.contains("\n    let kernel"), "{text}");
        assert!(text.contains("const PACKAGES"));

        // A boot setup needs to know the kernel.
        let o = Options {
            bootloader: Some(Bootloader::Limine),
            ..opts()
        };
        let err = infer(ws.path(), &o).unwrap_err().to_string();
        assert!(err.contains("--kernel"), "{err}");

        // --kernel picks one.
        let o = Options {
            kernel: Some("tool".into()),
            ..opts()
        };
        let plan = infer(ws.path(), &o).unwrap();
        assert_eq!(plan.kernel.as_ref().unwrap().package, "tool");
        assert_eq!(plan.libraries, ["kernel", "util"]);
    }

    #[test]
    fn kernel_flag_must_name_a_member_with_a_bin() {
        let ws = kernel_workspace(&[]);
        for (name, want) in [("nope", "no workspace member"), ("util", "no bin target")] {
            let o = Options {
                kernel: Some(name.into()),
                ..opts()
            };
            let err = infer(ws.path(), &o).unwrap_err().to_string();
            assert!(err.contains(want), "{name}: {err}");
        }
    }

    #[test]
    fn limine_reads_the_kernel_path_from_limine_conf() {
        let ws = kernel_workspace(&[(
            "limine.conf",
            "timeout: 0\n\n/My OS\n    protocol: limine\n    path: boot():/os/kernel.elf\n",
        )]);
        let o = Options {
            limine: Some("11.4.1".into()),
            ..opts()
        };
        let plan = infer(ws.path(), &o).unwrap();
        let boot = plan.boot.as_ref().unwrap();
        assert_eq!(boot.bootloader, Bootloader::Limine);
        assert_eq!(boot.limine_conf.as_deref(), Some("limine.conf"));
        assert_eq!(boot.kernel_path, "os/kernel.elf");
        let text = render(&plan);
        assert!(
            text.contains(
                "let limine = q.add(Download::limine(\"11.4.1\", \"BOOTX64.EFI\", \"\"));"
            )
        );
        assert!(text.contains("            .add(&limine, \"EFI/BOOT/BOOTX64.EFI\")"));
        assert!(text.contains(".add(\"limine.conf\", \"limine.conf\")"));
        assert!(text.contains(".add(&kernel, \"os/kernel.elf\"),"));
        assert!(text.contains(".rustc_flag(\"-Crelocation-model=static\")"));
        assert!(text.contains(".boot(BootMode::Uefi)"));
        assert!(text.contains("q.run(&kernel).runner(&qemu);"));
    }

    #[test]
    fn limine_without_a_version_or_config_comments_those_lines_out() {
        let ws = kernel_workspace(&[]);
        let o = Options {
            bootloader: Some(Bootloader::Limine),
            ..opts()
        };
        let plan = infer(ws.path(), &o).unwrap();
        let text = render(&plan);
        assert!(text.contains(
            "    // let limine = q.add(Download::limine(\"<version>\", \"BOOTX64.EFI\", \"\"));"
        ));
        assert!(text.contains("            // .add(&limine, "));
        assert!(text.contains("            // .add(\"limine.conf\", \"limine.conf\")"));
        assert!(text.contains(".add(&kernel, \"boot/kernel\"),"));
    }

    #[test]
    fn limine_kernel_path_reads_both_config_syntaxes() {
        assert_eq!(
            limine_kernel_path("/x\n    PATH: boot():/boot/kernel\n"),
            "boot/kernel"
        );
        assert_eq!(
            limine_kernel_path("/x\n  path: boot():/boot/kernel\n"),
            "boot/kernel"
        );
        assert_eq!(
            limine_kernel_path(":x\n  KERNEL_PATH=boot:///boot/kernel\n"),
            "boot/kernel"
        );
        assert_eq!(limine_kernel_path("timeout: 0\n"), "");
    }

    #[test]
    fn limine_flag_conflicts_with_another_bootloader() {
        let ws = kernel_workspace(&[]);
        let o = Options {
            bootloader: Some(Bootloader::Uefi),
            limine: Some("11.4.1".into()),
            ..opts()
        };
        assert!(infer(ws.path(), &o).is_err());
    }

    #[test]
    fn bootloader_none_leaves_the_runner_unspecified() {
        let ws = kernel_workspace(&[]);
        let text = render(&infer(ws.path(), &opts()).unwrap());
        assert!(!text.contains("Qemu::"), "{text}");
        assert!(text.contains("TODO: choose a runner"), "{text}");
        assert!(text.contains("    q.run(&app);\n"), "{text}");
        assert!(!text.contains("Esp::new("), "{text}");
    }

    #[test]
    fn proc_macro_members_are_left_out() {
        let ws = kernel_workspace(&[
            (
                "crates/derive/Cargo.toml",
                "[package]\nname = \"derive\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
                 [lib]\nproc-macro = true\n",
            ),
            ("crates/derive/src/lib.rs", ""),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.libraries, ["util"]);
    }

    #[test]
    fn refuses_to_overwrite_without_force() {
        let ws = kernel_workspace(&[("quon.rs", "// mine\n")]);
        let args = |force| InitArgs {
            targets: Vec::new(),
            kernel: None,
            bootloader: None,
            limine: None,
            force,
            dry_run: false,
        };
        let err = run_at(ws.path(), &args(false)).unwrap_err().to_string();
        assert!(err.contains("--force"), "{err}");
        assert_eq!(
            fs::read_to_string(ws.path().join("quon.rs")).unwrap(),
            "// mine\n"
        );

        run_at(ws.path(), &args(true)).unwrap();
        let text = fs::read_to_string(ws.path().join("quon.rs")).unwrap();
        assert!(text.contains("pub fn config(q: &mut Quon)"));
    }

    #[test]
    fn comment_wraps_at_80_columns() {
        let mut o = String::new();
        comment(&mut o, &"word ".repeat(30));
        assert!(o.lines().count() > 1);
        assert!(
            o.lines().all(|l| l.len() <= 80 && l.starts_with("    // ")),
            "{o}"
        );
    }

    const APP: &str = "[package]\nname = \"app\"\nversion = \"0.2.0\"\nedition = \"2024\"\n";

    #[test]
    fn a_project_without_a_target_builds_for_the_host() {
        let ws = workspace(&[("Cargo.toml", APP), ("src/main.rs", "fn main() {}\n")]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None);
        assert_eq!(plan.version, "0.2.0");
        assert_eq!(plan.libraries, ["app"]);
        let text = render(&plan);
        assert!(!text.contains("default_target"), "{text}");
        assert!(
            text.contains("    let app = q.add(Package::new(\"app\"));\n    q.run(&app);"),
            "{text}"
        );
        assert!(!text.contains("const PACKAGES"), "{text}");
        assert!(text.contains("q.host_tests().package(\"app\");"), "{text}");
        assert!(text.contains(", \"0.2.0\");"), "{text}");
        assert!(!text.contains("Profile"), "{text}");
        assert!(!text.contains("TODO"), "{text}");
        assert!(!text.contains("qemu"), "{text}");
    }

    #[test]
    fn a_host_workspace_with_several_bins_leaves_the_run_to_a_todo() {
        let ws = workspace(&[
            ("Cargo.toml", ROOT),
            ("crates/a/Cargo.toml", &APP.replace("app", "a")),
            ("crates/a/src/main.rs", "fn main() {}\n"),
            ("crates/b/Cargo.toml", &APP.replace("app", "b")),
            ("crates/b/src/main.rs", "fn main() {}\n"),
            ("crates/util/Cargo.toml", LIB),
            ("crates/util/src/lib.rs", ""),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None);
        assert_eq!(plan.libraries, ["a", "b", "util"]);
        let text = render(&plan);
        assert!(text.contains("//     q.run(&app);"), "{text}");
        assert!(!text.contains("\n    let app"), "{text}");
        assert!(
            text.contains("q.host_tests().packages(PACKAGES);"),
            "{text}"
        );
        assert!(!text.contains("//     quon run "), "{text}");
    }

    #[test]
    fn a_no_main_bin_without_a_target_stays_unassigned() {
        let ws = workspace(&[
            ("Cargo.toml", APP),
            ("src/main.rs", "#![no_std]\n#![no_main]\n"),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None);
        assert_eq!(plan.unassigned, ["app"]);
    }

    #[test]
    fn installed_targets_do_not_select_a_build_target() {
        let ws = workspace(&[
            ("Cargo.toml", &APP.replace("app", "xtask")),
            ("src/main.rs", "fn main() {}\n"),
            (
                "rust-toolchain.toml",
                "[toolchain]\nchannel='nightly'\ntargets=['thumbv7em-none-eabihf']\n",
            ),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None, "installed targets are not build intent");
        let text = render(&plan);
        assert!(
            text.contains("let app = q.add(Package::new(\"xtask\"))"),
            "{text}"
        );
        assert!(
            !text.contains("default_target") && !text.contains("Qemu::"),
            "{text}"
        );
    }

    #[test]
    fn a_firmware_package_without_a_target_is_deferred() {
        let ws = workspace(&[
            ("Cargo.toml", APP),
            ("src/main.rs", "#![no_std]\n#![no_main]\n"),
            ("memory.x", "MEMORY {}\n"),
            (
                "rust-toolchain.toml",
                "[toolchain]\nchannel='nightly'\ntargets=['thumbv7em-none-eabihf']\n",
            ),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.target, None);
        let text = render(&plan);
        assert!(text.contains("TODO:"), "{text}");
        assert!(
            !text.contains("x86_64") && !text.contains("Qemu::"),
            "{text}"
        );
        assert!(!text.contains("    let app = q.add("), "{text}");
        assert!(!text.contains("q.host_tests().package(\"app\")"), "{text}");
    }

    #[test]
    fn a_selected_firmware_target_keeps_host_tools_on_the_host() {
        let ws = kernel_workspace(&[
            (
                ".cargo/config.toml",
                "[build]\ntarget='thumbv7em-none-eabihf'\n",
            ),
            ("crates/xtask/Cargo.toml", &APP.replace("app", "xtask")),
            ("crates/xtask/src/main.rs", "fn main() {}\n"),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.kernel.as_ref().unwrap().package, "kernel");
        let text = render(&plan);
        assert!(text.contains(".target(&Target::host())"), "{text}");
        assert!(text.contains("\"xtask\""), "{text}");
        assert!(!text.contains("Qemu::"), "{text}");
    }

    #[test]
    fn metadata_discovery_does_not_resolve_registry_dependencies() {
        let ws = workspace(&[
            (
                "Cargo.toml",
                &format!("{APP}\n[dependencies]\nquon-init-nonexistent-package='999.0.0'\n"),
            ),
            ("src/main.rs", "fn main() {}\n"),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.kernel.as_ref().unwrap().package, "app");
        assert!(!ws.path().join("Cargo.lock").exists());
    }

    #[test]
    fn multiple_binaries_use_default_run_or_leave_a_todo() {
        let ws = workspace(&[
            ("Cargo.toml", APP),
            ("src/bin/a.rs", "fn main() {}\n"),
            ("src/bin/b.rs", "fn main() {}\n"),
        ]);
        let plan = infer(ws.path(), &opts()).unwrap();
        assert!(matches!(plan.kernel, Err(NoKernel::SeveralTargets { .. })));
        assert!(render(&plan).contains(".bin(\"<binary>\")"));
        fs::write(
            ws.path().join("Cargo.toml"),
            format!("{APP}default-run='b'\n"),
        )
        .unwrap();
        let plan = infer(ws.path(), &opts()).unwrap();
        assert_eq!(plan.kernel.as_ref().unwrap().bin, "b");
        assert!(render(&plan).contains(".bin(\"b\")"));
    }

    #[test]
    fn a_boot_request_without_a_target_leaves_the_boot_setup_pending() {
        let ws = kernel_workspace(&[(".cargo/config.toml", "")]);
        let plan = infer(
            ws.path(),
            &Options {
                bootloader: Some(Bootloader::Limine),
                ..opts()
            },
        )
        .unwrap();
        let text = render(&plan);
        assert_eq!(plan.target, None);
        assert!(text.contains("TODO: choose the boot target"), "{text}");
        assert!(
            !text.contains("Esp::") && !text.contains("Qemu::"),
            "{text}"
        );
    }

    #[test]
    fn a_workspace_member_directory_is_not_a_generation_root() {
        let ws = kernel_workspace(&[]);
        let err = infer(&ws.path().join("crates/kernel"), &opts())
            .unwrap_err()
            .to_string();
        assert!(err.contains("run quon init at the workspace root"), "{err}");
    }

    #[test]
    fn rejects_a_directory_without_cargo_toml() {
        let ws = workspace(&[]);
        let err = infer(ws.path(), &opts()).unwrap_err().to_string();
        assert!(err.contains("existing Cargo workspace"), "{err}");
    }
}
