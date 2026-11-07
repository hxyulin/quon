//! Atomic replacement for generated state, with explicit durability policy.

use crate::error::{Error, Result};
use std::io::Write;
use std::path::Path;

/// Whether a successful write must flush the file to disk before replacement.
pub(crate) enum Durability {
    /// Disposable cache state is rebuilt if a crash loses or corrupts it.
    Cache,
    /// Committed lock state must be flushed before replacing the old file.
    Sync,
}

/// Write beside the destination so persistence is one atomic rename.
/// Temporary files are removed on every failure, including failed persistence.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], durability: Durability) -> Result<()> {
    let io = |source| Error::Io {
        path: path.to_path_buf(),
        source,
    };
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(io)?;
    let name = path
        .file_name()
        .ok_or_else(|| Error::Config(format!("output path has no filename: {}", path.display())))?;
    let mut file = tempfile::Builder::new()
        .prefix(&format!("{}.tmp.", name.to_string_lossy()))
        .tempfile_in(parent)
        .map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    if matches!(durability, Durability::Sync) {
        file.as_file().sync_all().map_err(io)?;
    }
    file.persist(path).map_err(|e| io(e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_existing_content_and_cleans_up_after_failed_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        write_atomic(&path, b"old", Durability::Cache).unwrap();
        write_atomic(&path, b"new", Durability::Sync).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(write_atomic(&path, b"cannot replace a directory", Durability::Cache).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
