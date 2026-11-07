//! Source-only host vendoring, consumed by an ordinary Cargo build job.

use super::lockfile::{HostSourcePin, VendorLock};
use crate::compile::BuildLayout;
use crate::error::{Error, Result};
use quon_model::{BuildModel, DepSource, TargetSpec};
use std::path::Path;

fn write_changed(path: &Path, bytes: &[u8]) -> Result<()> {
    // Cargo owns freshness. Preserve mtimes when regenerating identical inputs.
    if std::fs::read(path).ok().as_deref() != Some(bytes) {
        crate::files::write_atomic(path, bytes, crate::files::Durability::Cache)?;
    }
    Ok(())
}

pub(super) fn write_workspace(model: &BuildModel, workspace: &Path, project: &Path) -> Result<()> {
    let text =
        super::manifest_gen::generate_vendor_cargo_toml(&model.external_deps, TargetSpec::Host)?;
    let mut manifest: toml::Table = toml::from_str(&text)
        .map_err(|e| Error::Config(format!("generated host dependency manifest: {e}")))?;
    let dependencies = manifest
        .entry("dependencies")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .expect("dependency table");
    for (_, dep) in model
        .external_deps
        .iter()
        .filter(|(_, d)| d.target == TargetSpec::Host)
    {
        if let DepSource::Path { path } = &dep.source {
            let path = project.join(path);
            let manifest_path = path.join("Cargo.toml");
            let text = std::fs::read_to_string(&manifest_path).map_err(|source| {
                if source.kind() == std::io::ErrorKind::NotFound {
                    Error::Config(format!(
                        "path dependency '{}' has no Cargo.toml at {}",
                        dep.name,
                        manifest_path.display()
                    ))
                } else {
                    Error::Io {
                        path: manifest_path.clone(),
                        source,
                    }
                }
            })?;
            let manifest: toml::Table = toml::from_str(&text)
                .map_err(|e| Error::Config(format!("{}: {e}", manifest_path.display())))?;
            let package = manifest
                .get("package")
                .and_then(|p| p.get("name"))
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    Error::Config(format!("{} has no package.name", manifest_path.display()))
                })?;
            dependencies.insert(
                dep.name.clone(),
                toml::Value::Table(toml::Table::from_iter([
                    ("package".into(), toml::Value::String(package.into())),
                    (
                        "path".into(),
                        toml::Value::String(path.to_string_lossy().into_owned()),
                    ),
                    (
                        "default-features".into(),
                        toml::Value::Boolean(dep.default_features),
                    ),
                    (
                        "features".into(),
                        toml::Value::Array(
                            dep.features
                                .iter()
                                .cloned()
                                .map(toml::Value::String)
                                .collect(),
                        ),
                    ),
                ])),
            );
        }
    }
    // Cargo reads profiles only from its workspace root. Keep the user's
    // native settings when the root is this generated dependency workspace.
    if let Some(root) = &model.profile_workspace {
        let path = root.join("Cargo.toml");
        let text = std::fs::read_to_string(&path).map_err(|source| Error::Io {
            path: path.clone(),
            source,
        })?;
        let source: toml::Table =
            toml::from_str(&text).map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
        if let Some(profile) = source.get("profile") {
            manifest.insert("profile".into(), profile.clone());
        }
    }
    let text = toml::to_string(&manifest)
        .map_err(|e| Error::Config(format!("host dependency manifest: {e}")))?;
    write_changed(&workspace.join("Cargo.toml"), text.as_bytes())?;
    write_changed(
        &workspace.join("lib.rs"),
        b"// Generated host dependency root.\n",
    )
}

pub(super) fn pin_workspace(layout: &BuildLayout, source_config: &str) -> Result<HostSourcePin> {
    let path = layout.vendor_workspace_dir().join("Cargo.lock");
    let lockfile = std::fs::read_to_string(&path).map_err(|source| Error::Io { path, source })?;
    let mut config: toml::Table = toml::from_str(source_config)
        .map_err(|e| Error::Config(format!("Cargo vendor source configuration: {e}")))?;
    // Cargo prints an absolute vendor directory. It is a build location,
    // not a source pin; reconstruct it on the machine doing the build.
    if let Some(vendored) = config
        .get_mut("source")
        .and_then(toml::Value::as_table_mut)
        .and_then(|sources| sources.get_mut("vendored-sources"))
        .and_then(toml::Value::as_table_mut)
    {
        vendored.remove("directory");
    }
    let config = toml::to_string(&config)
        .map_err(|e| Error::Config(format!("Cargo vendor configuration: {e}")))?;
    Ok(HostSourcePin { lockfile, config })
}

pub(crate) fn prepare(
    model: &BuildModel,
    layout: &BuildLayout,
    project: &Path,
) -> Result<cargo_metadata::Metadata> {
    let lock = VendorLock::load(&layout.quon_lock(project))?
        .ok_or_else(|| Error::Config("missing quon.lock; run `quon vendor`".into()))?;
    let workspace = layout.vendor_workspace_dir();
    write_workspace(model, &workspace, project)?;
    let pin = match lock.host_lock {
        Some(pin) => pin,
        // Older source pins remain usable when their generated Cargo.lock is
        // available. A cold checkout needs one source-only vendor refresh.
        None => {
            if !workspace.join("Cargo.lock").is_file() {
                return Err(Error::Config("quon.lock predates portable host source pins; run `quon vendor` once to refresh it".into()));
            }
            pin_workspace(
                layout,
                "[source.crates-io]\nreplace-with='vendored-sources'\n[source.vendored-sources]\n",
            )?
        }
    };
    write_changed(&workspace.join("Cargo.lock"), pin.lockfile.as_bytes())?;
    let mut config: toml::Table = toml::from_str(&pin.config)
        .map_err(|e| Error::Config(format!("host source configuration in quon.lock: {e}")))?;
    let sources = config
        .entry("source")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .ok_or_else(|| Error::Config("host source table in quon.lock".into()))?;
    // Empty path-only graphs need no source replacement. When Cargo emitted
    // one, restore its runtime directory, including git source replacements.
    if let Some(vendor) = sources.get_mut("vendored-sources") {
        vendor
            .as_table_mut()
            .ok_or_else(|| Error::Config("vendored source table in quon.lock".into()))?
            .insert(
                "directory".into(),
                toml::Value::String(layout.vendor_dir(project).to_string_lossy().into_owned()),
            );
    }
    let text = toml::to_string(&config)
        .map_err(|e| Error::Config(format!("host Cargo configuration: {e}")))?;
    write_changed(&workspace.join(".cargo/config.toml"), text.as_bytes())?;
    cargo_metadata::MetadataCommand::new()
        .manifest_path(workspace.join("Cargo.toml"))
        .current_dir(&workspace)
        .other_options(vec!["--frozen".into(), "--offline".into()])
        .exec()
        .map_err(|e| Error::Config(format!("host dependency sources: {e}")))
}
