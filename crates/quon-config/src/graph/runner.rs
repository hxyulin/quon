//! Explicit actions served by the existing executable runner-plugin protocol.

use super::{Action, Build, Dependency, Executable, File, check_graph};
use crate::{ConfigError, Plugin, Quon, Result};
use quon_model::graph::ActionKind;
use std::collections::BTreeMap;
use std::time::Duration;

/// One runner invocation, independent of compiler profiles and command selection.
#[derive(Debug, Clone)]
pub struct Run {
    action: Action,
}

impl Run {
    /// Supply an artifact path as a top-level plugin setting, declaring its input.
    pub fn setting_file(&mut self, name: impl Into<String>, file: &File) -> &mut Self {
        check_graph(&self.action.state, &file.state);
        let name = name.into();
        let pointer = format!("/{}", name.replace('~', "~0").replace('/', "~1"));
        let mut state = self.action.state.borrow_mut();
        let ActionKind::Runner {
            settings,
            file_settings,
            ..
        } = &mut state.graph.actions[self.action.id].recipe
        else {
            unreachable!("runner handles refer to runner recipes")
        };
        settings.insert(name, serde_json::Value::Null);
        file_settings.insert(pointer, file.artifact.clone());
        drop(state);
        self
    }

    /// Limit this invocation's running time.
    pub fn timeout(&mut self, timeout: Duration) -> &mut Self {
        let mut state = self.action.state.borrow_mut();
        let ActionKind::Runner { timeout_secs, .. } =
            &mut state.graph.actions[self.action.id].recipe
        else {
            unreachable!("runner handles refer to runner recipes")
        };
        *timeout_secs = Some(timeout.as_secs());
        drop(state);
        self
    }
}

impl From<&Run> for Dependency {
    fn from(run: &Run) -> Self {
        Dependency::from(&run.action)
    }
}

/// Register an invocation of an installed or built-in runner plugin.
/// Plugin-crate loading and custom Rust task workers are separate from this protocol.
pub fn run(
    b: &mut Build,
    name: impl Into<String>,
    plugin: Plugin,
    binary: &Executable,
) -> Result<Run> {
    check_graph(&b.state, &binary.file.state);
    let mut q = Quon::new();
    q.add(plugin);
    let raw = q.into_raw()?;
    let (_, runner) = raw
        .runners
        .iter()
        .next()
        .expect("Plugin declares one runner");
    let Some(quon_model::RunnerKind::Plugin(plugin)) = &runner.kind else {
        return Err(ConfigError::new("expected plugin settings"));
    };
    let action = b.add_action(
        name,
        ActionKind::Runner {
            plugin: plugin.plugin.clone(),
            settings: plugin.settings.clone(),
            binary: binary.file.artifact.clone(),
            file_settings: BTreeMap::new(),
            target: binary.target.clone(),
            timeout_secs: None,
        },
    );
    Ok(Run { action })
}
