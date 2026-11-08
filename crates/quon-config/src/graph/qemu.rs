//! QEMU rule with explicit executable and boot-directory inputs.

use super::{Action, Build, Directory, Executable, check_graph};
use crate::{Quon, Result};
use quon_model::graph::ActionKind;
use std::collections::BTreeMap;
use std::time::Duration;

/// Inputs and settings of one QEMU launch. It is never cached.
#[derive(Debug, Clone)]
pub struct Boot {
    settings: crate::Qemu,
    executable: Executable,
    directory: Option<Directory>,
    target: Option<String>,
    timeout: Option<Duration>,
}

impl Boot {
    /// Launch this executable with these QEMU settings.
    pub fn new(settings: crate::Qemu, executable: &Executable) -> Self {
        Self {
            settings,
            executable: executable.clone(),
            directory: None,
            target: executable.target.clone(),
            timeout: None,
        }
    }
    /// Mount exactly this assembled directory for UEFI boot.
    pub fn uefi(mut self, directory: &Directory) -> Self {
        self.directory = Some(directory.clone());
        self.settings = self.settings.boot(crate::BootMode::Uefi);
        self
    }
    /// Target triple used by the runner for architecture-specific settings.
    pub fn target(mut self, target: impl Into<String>) -> Self {
        self.target = Some(target.into());
        self
    }
    /// Kill QEMU after this duration, reporting failure.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// Register a launch action, reusing the existing QEMU runner protocol.
pub fn boot(b: &mut Build, name: impl Into<String>, boot: Boot) -> Result<Action> {
    check_graph(&b.state, &boot.executable.file.state);
    if let Some(dir) = &boot.directory {
        check_graph(&b.state, &dir.file.state);
    }
    let mut q = Quon::new();
    q.add(boot.settings);
    let raw = q.into_raw()?;
    let (_, runner) = raw.runners.iter().next().expect("Qemu declares a runner");
    let Some(quon_model::RunnerKind::Qemu(settings)) = &runner.kind else {
        unreachable!("Qemu declares Qemu settings")
    };
    let mut settings: BTreeMap<String, serde_json::Value> = serde_json::from_value(
        serde_json::to_value(settings).map_err(|e| crate::ConfigError::new(e.to_string()))?,
    )
    .map_err(|e| crate::ConfigError::new(e.to_string()))?;
    settings.remove("span");
    let mut file_settings = BTreeMap::new();
    if let Some(directory) = boot.directory {
        settings.insert("esp".into(), serde_json::json!({"dir": null}));
        file_settings.insert("/esp/dir".into(), directory.file.artifact);
    }
    Ok(b.add_action(
        name,
        ActionKind::Runner {
            plugin: "qemu".into(),
            settings,
            binary: boot.executable.file.artifact,
            file_settings,
            target: boot.target,
            timeout_secs: boot.timeout.map(|d| d.as_secs()),
        },
    ))
}
