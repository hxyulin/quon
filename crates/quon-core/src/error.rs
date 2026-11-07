#[cfg(test)]
use quon_model::SourceSpan;
use std::path::PathBuf;
use thiserror::Error;

pub use quon_model::diagnostic::{Diagnostic, Level};

/// Top-level error type for `quon-core`.
#[derive(Debug, Error)]
pub enum Error {
    #[error("script error: {0}")]
    Script(String),

    #[error("{}", render_diagnostics(.0))]
    Diagnostics(Vec<Diagnostic>),

    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("configuration error: {0}")]
    Config(String),

    #[error("compile error: {0}")]
    Compile(String),

    #[error("download '{name}': {message}")]
    Download { name: String, message: String },

    #[error("profile '{profile}' has no run binary; name one with `q.run(..)` in quon.rs")]
    NoRunBinary { profile: String },

    #[error(
        "profile '{profile}' has no runner; add one with `q.add(Qemu::new(..))`, \
         `Command::new(..)` or `Plugin::new(..)` and pass it to `q.run(..).runner(..)`"
    )]
    NoRunner { profile: String },

    #[error(
        "runner '{runner}': program '{program}' not found on PATH; install it or change the \
         program its `Qemu::new(..)` or `Command::new(..)` names in quon.rs"
    )]
    RunnerProgramNotFound { runner: String, program: String },

    #[error(
        "runner '{runner}' is a {kind} runner; {option} needs a QEMU runner or another \
         runner plugin"
    )]
    QemuOnlyOption {
        runner: String,
        kind: &'static str,
        option: &'static str,
    },

    #[error(
        "runner '{runner}' uses the '{plugin}' runner plugin, which is not built into quon, \
         and `quon-runner-{plugin}` is not on PATH"
    )]
    RunnerPluginNotFound { runner: String, plugin: String },

    /// An error a runner plugin reported. Its message is shown as it
    /// is: the plugin words it for the user.
    #[error("{0}")]
    Runner(String),

    #[error("the run exceeded its timeout and was killed")]
    RunTimeout,

    #[error("failed to spawn '{binary}': {source}")]
    QemuSpawnFailed {
        binary: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to spawn rust-objcopy at {binary}: {source}", binary = .binary.display())]
    ObjcopySpawnFailed {
        binary: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("QEMU run killed by signal {signal} (cleanly torn down by quon)")]
    KilledBySignal { signal: i32 },
}

fn render_diagnostics(diags: &[Diagnostic]) -> String {
    diags
        .iter()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

pub type Result<T> = std::result::Result<T, Error>;

impl From<quon_runner::RunnerError> for Error {
    fn from(e: quon_runner::RunnerError) -> Self {
        Error::Runner(e.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_error_no_span() {
        let d = Diagnostic::error("msg");
        assert_eq!(d.to_string(), "error: msg");
    }

    #[test]
    fn diagnostic_error_with_span() {
        let d = Diagnostic::error("msg").with_span(SourceSpan::point("foo.rs", 10, 3));
        assert_eq!(d.to_string(), "foo.rs:10:3: error: msg");
    }

    #[test]
    fn diagnostic_with_note() {
        let d = Diagnostic::error("msg").with_note("hint");
        assert_eq!(d.to_string(), "error: msg\n    note: hint");
    }

    #[test]
    fn error_diagnostics_joins_with_newlines() {
        let e = Error::Diagnostics(vec![
            Diagnostic::error("first"),
            Diagnostic::warning("second"),
        ]);
        assert_eq!(e.to_string(), "error: first\nwarning: second");
    }
}
