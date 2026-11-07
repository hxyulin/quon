//! Load `.kconfig` declarations through the external `quon-kconfig` frontend.
//!
//! Freshness: invoke the plugin on every model evaluation. Its input list
//! is descriptive; no parsed result is cached, so edits to nested includes
//! and replacements of the plugin take effect on the next evaluation.

use crate::error::{Error, Result};
use quon_model::config_frontend::{Declarations, Request, Response, VERSION};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Load options and presets using `$QUON_KCONFIG`, or `quon-kconfig` on PATH.
///
/// The plugin reads the file syntax; core still merges declarations,
/// resolves options and generates the configuration crate.
pub fn load_kconfig(path: &Path) -> Result<Declarations> {
    let program = std::env::var_os("QUON_KCONFIG").unwrap_or_else(|| "quon-kconfig".into());
    let path = std::path::absolute(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let context = || {
        format!(
            "quon-kconfig ({}) loading {}",
            program.to_string_lossy(),
            path.display()
        )
    };
    let request = serde_json::to_vec(&Request {
        version: VERSION,
        path: path.clone(),
    })
    .map_err(|e| Error::Config(format!("{}: encode request: {e}", context())))?;
    let mut child = Command::new(&program)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::Config(format!(
            "{}: could not start plugin: {e}; install quon-kconfig with `cargo install --git https://github.com/hxyulin/quon.git quon-kconfig`, or set QUON_KCONFIG to its executable",
            context()
        )))?;
    // Closing stdin terminates the JSON request before the plugin reads it.
    let sent = child
        .stdin
        .take()
        .expect("piped plugin stdin")
        .write_all(&request);
    if let Err(e) = sent {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Config(format!("{}: write request: {e}", context())));
    }
    let output = child
        .wait_with_output()
        .map_err(|e| Error::Config(format!("{}: wait for plugin: {e}", context())))?;
    if !output.status.success() {
        return Err(Error::Config(format!(
            "{}: plugin failed ({}): {}",
            context(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let response: Response = serde_json::from_slice(&output.stdout)
        .map_err(|e| Error::Config(format!("{}: invalid plugin response: {e}", context())))?;
    if response.version != VERSION {
        return Err(Error::Config(format!(
            "{}: configuration frontend protocol version {} is not supported; expected {VERSION}",
            context(),
            response.version
        )));
    }
    match response.result {
        Ok(declarations) => Ok(declarations),
        Err(diagnostics) if !diagnostics.is_empty() => Err(Error::Diagnostics(diagnostics)),
        Err(_) => Err(Error::Config(format!(
            "{}: plugin failed without diagnostics",
            context()
        ))),
    }
}
