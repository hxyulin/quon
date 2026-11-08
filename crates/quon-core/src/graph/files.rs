use super::{Outputs, action_directory};
use crate::{Error, Result};
use quon_model::graph::{Artifact, BuildGraph, OutputKind};
use std::path::{Component, Path, PathBuf};

pub(super) fn io<T>(path: &Path, result: std::io::Result<T>) -> Result<T> {
    result.map_err(|source| Error::Io {
        path: path.into(),
        source,
    })
}

pub(super) fn relative(name: &str) -> Result<&Path> {
    let path = Path::new(name);
    if name.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(Error::Config(format!(
            "output '{name}' must be a non-empty relative path without '..'"
        )));
    }
    Ok(path)
}

pub(super) fn resolve(root: &Path, artifact: &Artifact, outputs: &Outputs) -> Result<PathBuf> {
    match artifact {
        Artifact::Source { path } => Ok(root.join(path)),
        Artifact::Output { action, name } => outputs
            .get(&(*action, name.clone()))
            .cloned()
            .ok_or_else(|| {
                Error::Config(format!("action {action} does not produce output '{name}'"))
            }),
        Artifact::Program { name } => {
            let path = Path::new(name);
            let path = if path.is_absolute() || path.components().count() > 1 {
                root.join(path)
            } else {
                std::env::var_os("PATH")
                    .into_iter()
                    .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
                    .map(|dir| dir.join(name))
                    .find(|path| path.is_file())
                    .ok_or_else(|| {
                        Error::Config(format!("host program '{name}' was not found on PATH"))
                    })?
            };
            // Package managers commonly expose tools through symlinks. Track the
            // actual executable bytes, while resolving PATH afresh on every invocation.
            io(&path, std::fs::canonicalize(&path))
        }
    }
}

pub(super) fn output_paths(
    root: &Path,
    graph: &BuildGraph,
    id: usize,
    outputs: impl IntoIterator<Item = (String, OutputKind)>,
) -> Result<Outputs> {
    let dir = action_directory(root, &graph.actions[id])?.join("out");
    outputs
        .into_iter()
        .map(|(name, _)| Ok(((id, name.clone()), dir.join(relative(&name)?))))
        .collect()
}

/// Hash path names, contents, tree membership and permissions. Never trust mtimes alone.
pub(super) fn digest(path: &Path) -> Result<String> {
    fn visit(path: &Path, hash: &mut blake3::Hasher) -> Result<()> {
        let metadata = io(path, std::fs::symlink_metadata(path))?;
        if metadata.file_type().is_symlink() {
            return Err(Error::Config(format!(
                "tracked input '{}' is a symlink; use its resolved source explicitly",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            hash.update(&metadata.permissions().mode().to_le_bytes());
        }
        if metadata.is_dir() {
            hash.update(b"directory");
            let mut entries = io(path, std::fs::read_dir(path))?
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|source| Error::Io {
                    path: path.into(),
                    source,
                })?;
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let name = entry.file_name();
                let bytes = name.as_encoded_bytes();
                hash.update(&(bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
                visit(&entry.path(), hash)?;
            }
        } else if metadata.is_file() {
            hash.update(b"file");
            hash.update(&metadata.len().to_le_bytes());
            let mut file = io(path, std::fs::File::open(path))?;
            io(path, std::io::copy(&mut file, hash))?;
        } else {
            return Err(Error::Config(format!(
                "tracked input '{}' is not a regular file or directory",
                path.display()
            )));
        }
        Ok(())
    }
    let mut hash = blake3::Hasher::new();
    visit(path, &mut hash)?;
    Ok(hash.finalize().to_hex().to_string())
}

pub(super) fn copy(source: &Path, destination: &Path) -> Result<()> {
    let metadata = io(source, std::fs::symlink_metadata(source))?;
    if metadata.file_type().is_symlink() {
        return Err(Error::Config(format!(
            "cannot copy tracked symlink '{}'",
            source.display()
        )));
    }
    if metadata.is_dir() {
        io(destination, std::fs::create_dir_all(destination))?;
        let mut entries = io(source, std::fs::read_dir(source))?
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|source_error| Error::Io {
                path: source.into(),
                source: source_error,
            })?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            copy(&entry.path(), &destination.join(entry.file_name()))?;
        }
        io(
            destination,
            std::fs::set_permissions(destination, metadata.permissions()),
        )?;
        return Ok(());
    }
    if let Some(parent) = destination.parent() {
        io(parent, std::fs::create_dir_all(parent))?;
    }
    io(source, std::fs::copy(source, destination))?;
    Ok(())
}

pub(super) fn replace_tree(staging: tempfile::TempDir, destination: &Path) -> Result<()> {
    if destination.exists() {
        io(destination, std::fs::remove_dir_all(destination))?;
    }
    io(destination, std::fs::rename(staging.path(), destination))?;
    Ok(())
}
