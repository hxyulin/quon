//! CLI adapter for scripts that explicitly construct a build graph.

use crate::cli::{Cli, Command, ExplainCommand};
use crate::output::Shell;
use anyhow::{Context, Result, bail};
use quon_core::config::{
    DEFAULT_ENV_PREFIX, load_env_overrides, load_override_file, merge_overrides,
};
use std::path::Path;

/// Detect graph scripts without evaluating legacy scripts twice.
pub fn is_graph(cwd: &Path) -> Result<bool> {
    let root = quon_core::find_project_root(cwd)?;
    Ok(quon_core::script_runner::cache::is_graph_script(
        &root.join("quon.rs"),
    )?)
}

/// Evaluate once with invocation options, then select an explicit step.
pub fn run(cli: &Cli, cwd: &Path, shell: &mut Shell) -> Result<()> {
    // Library callers may use /var while a process cwd reports /private/var on
    // macOS. Generated input paths must have one spelling in both invocations.
    let root = quon_core::find_project_root(cwd)?.canonicalize()?;
    if let Command::Clean(args) = &cli.command {
        if args.keep_sysroot {
            bail!(
                "--keep-sysroot is not supported for explicit graphs; their Rust actions own separate build directories"
            );
        }
        let path = root.join("build");
        quon_core::clean(&quon_core::BuildLayout::new(&path, "graph"), false)?;
        return Ok(());
    }
    if let Command::Fmt(args) = &cli.command {
        let mut command = std::process::Command::new("cargo");
        command.current_dir(&root).args(["fmt", "--all"]);
        if args.check {
            command.arg("--check");
        }
        if !command.status()?.success() {
            bail!("cargo fmt failed");
        }
        let mut script = std::process::Command::new("rustfmt");
        script
            .current_dir(&root)
            .arg(root.join("quon.rs"))
            .args(["--edition", "2024"]);
        if args.check {
            script.arg("--check");
        }
        if !script.status()?.success() {
            bail!("formatting quon.rs failed");
        }
        return Ok(());
    }
    let override_file = cli
        .config_file
        .clone()
        .unwrap_or_else(|| root.join(".quon-config"));
    let file = if override_file.exists() {
        load_override_file(&override_file)?
    } else {
        Default::default()
    };
    let overrides = merge_overrides(file, load_env_overrides(DEFAULT_ENV_PREFIX));
    let layout = quon_core::BuildLayout::new(root.join("build"), "graph-script");
    let rustc = quon_core::RustcInfo::load_or_probe(&layout)?;
    let raw = quon_core::script_runner::compile_and_run_with(
        &root,
        layout.root(),
        &rustc,
        &quon_core::script_runner::Evaluation {
            profile: cli.profile_name().unwrap_or("dev").into(),
            overrides,
        },
    )?;
    let mut graph = raw.graph.context("build function did not emit a graph")?;
    if let Command::Configure(args) = &cli.command {
        quon_core::graph::configure(&root, &graph, args.entry.as_deref(), args.output.as_deref())?;
        return Ok(());
    }
    let mut options = quon_core::graph::Options {
        jobs: cli.jobs,
        verbose: cli.verbose,
        color: shell.color(),
        runners: super::runners(),
        ..Default::default()
    };
    if cli.target.is_some() {
        bail!(
            "explicit graphs select targets in their Rust rules; --target does not override graph declarations"
        );
    }
    let mut dry_run = false;
    let selected = match &cli.command {
        Command::Build(args) => args.entry.as_deref(),
        Command::Check(args) => Some(args.entry.as_deref().unwrap_or("check")),
        Command::Clippy(args) => {
            options.lint_args.clone_from(&args.lint_args);
            Some(args.entry.as_deref().unwrap_or("clippy"))
        }
        Command::Run(args) => {
            options.extra_args = args
                .extra
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            options.no_build = args.no_build;
            options.gdb = args.gdb;
            options.timeout_secs = args.timeout;
            options.boot_mode = if args.uefi {
                Some(quon_core::model::BootMode::Uefi)
            } else if args.direct {
                Some(quon_core::model::BootMode::Direct)
            } else if args.bios {
                Some(quon_core::model::BootMode::Bios)
            } else {
                None
            };
            dry_run = args.dry_run;
            Some(args.entry.as_deref().unwrap_or("run"))
        }
        Command::Test(args) => {
            options.extra_args = args
                .extra
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            options.no_build = args.no_build;
            options.timeout_secs = args.timeout;
            options.filter.clone_from(&args.filter);
            options.boot_mode = if args.uefi {
                Some(quon_core::model::BootMode::Uefi)
            } else if args.direct {
                Some(quon_core::model::BootMode::Direct)
            } else {
                None
            };
            dry_run = args.dry_run;
            if args.entry.is_some() {
                args.entry.as_deref()
            } else if args.host || args.integration || args.boot {
                let mut selection = quon_core::model::graph::Step::default();
                for (selected, name) in [
                    (args.host, "test-host"),
                    (args.integration, "test-integration"),
                    (args.boot, "test-boot"),
                ] {
                    if selected {
                        selection.steps.insert(name.into());
                    }
                }
                graph.steps.insert("<selected-tests>".into(), selection);
                Some("<selected-tests>")
            } else {
                Some("test")
            }
        }
        Command::Explain(ExplainCommand::Plan { step }) => {
            print!("{}", quon_core::graph::describe(&graph, step.as_deref())?);
            return Ok(());
        }
        _ => bail!(
            "this command has not been connected to explicit graphs; use build <step>, run, test, check, clippy, fmt, clean, or explain plan"
        ),
    };
    if dry_run {
        print!("{}", quon_core::graph::describe(&graph, selected)?);
    } else {
        quon_core::graph::execute(&root, &graph, selected, &options)?;
    }
    Ok(())
}
