//! Serve the configuration frontend protocol for `quon build` and `quon kconfig`.

use quon_model::config_frontend::{Request, Response, VERSION};
use quon_model::diagnostic::Diagnostic;
use std::io::{self, Write};
use std::process::ExitCode;

fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let request: Request = serde_json::from_reader(io::stdin().lock())?;
    let result = if request.version != VERSION {
        Err(vec![Diagnostic::error(format!(
            "configuration frontend protocol version {} is not supported; quon-kconfig speaks {VERSION}",
            request.version
        ))])
    } else {
        quon_kconfig::load_kconfig(&request.path)
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(
        &mut stdout,
        &Response {
            version: VERSION,
            result,
        },
    )?;
    stdout.write_all(b"\n")?;
    Ok(())
}

fn main() -> ExitCode {
    match serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("quon-kconfig: {error}");
            ExitCode::FAILURE
        }
    }
}
