//! Cargo's public metadata and message types at the subprocess boundary.

use crate::error::{Error, Result};
use cargo_metadata::{Artifact, Message, Metadata, MetadataCommand, TargetKind};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Discover workspace members without resolving or downloading dependencies.
/// Read on each invocation: a manifest edit must affect the running script.
pub(crate) fn workspace_metadata(root: &Path) -> Result<Metadata> {
    let root = std::path::absolute(root).map_err(|source| Error::Io {
        path: root.to_path_buf(),
        source,
    })?;
    MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .current_dir(&root)
        .no_deps()
        .other_options(vec!["--offline".into()])
        .exec()
        .map_err(|e| Error::Config(format!("Cargo workspace {}: {e}", root.display())))
}

/// Files for one library unit, preserving Cargo's opaque package identity.
pub(crate) struct LibraryArtifact {
    pub(crate) artifact: Artifact,
    pub(crate) linkable: PathBuf,
    pub(crate) metadata: Option<PathBuf>,
}

impl LibraryArtifact {
    /// Metadata lives beside the real library, unlike uplifted output copies.
    /// Prefer that directory so rustc does not find an rlib with only a stub.
    pub(crate) fn search_dir(&self) -> Option<&Path> {
        self.metadata.as_deref().unwrap_or(&self.linkable).parent()
    }
}

/// Consume Cargo messages using its maintained schema. Other message kinds,
/// text lines, and malformed records cannot identify a usable library.
pub(crate) fn libraries(stdout: &[u8]) -> impl Iterator<Item = LibraryArtifact> + '_ {
    Message::parse_stream(stdout).filter_map(|message| {
        let Message::CompilerArtifact(artifact) = message.ok()? else {
            return None;
        };
        library(artifact)
    })
}

pub(crate) fn library(artifact: Artifact) -> Option<LibraryArtifact> {
    let proc_macro = artifact.target.kind.contains(&TargetKind::ProcMacro);
    if !proc_macro
        && !artifact
            .target
            .kind
            .iter()
            .any(|k| matches!(k, TargetKind::Lib | TargetKind::RLib))
    {
        return None;
    }
    let metadata = if proc_macro {
        None
    } else {
        artifact
            .filenames
            .iter()
            .find(|p| has_extension(p.as_std_path(), &["rmeta"]))
            .map(|p| p.clone().into_std_path_buf())
    };
    let linkable = if proc_macro {
        artifact
            .filenames
            .iter()
            .find(|p| has_extension(p.as_std_path(), &["dylib", "so", "dll"]))?
            .clone()
            .into_std_path_buf()
    } else {
        let reported = artifact
            .filenames
            .iter()
            .find(|p| has_extension(p.as_std_path(), &["rlib"]))?;
        metadata
            .as_ref()
            .map(|m| m.with_extension("rlib"))
            .unwrap_or_else(|| reported.clone().into_std_path_buf())
    };
    Some(LibraryArtifact {
        artifact,
        linkable,
        metadata,
    })
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        extensions
            .iter()
            .any(|wanted| e.eq_ignore_ascii_case(wanted))
    })
}

/// All library search paths, even when several versions share a target name.
pub(crate) fn search_dirs<'a>(
    libraries: impl IntoIterator<Item = &'a LibraryArtifact>,
) -> BTreeSet<PathBuf> {
    libraries
        .into_iter()
        .filter_map(|a| a.search_dir().map(Path::to_path_buf))
        .collect()
}

pub(crate) fn package_env(
    name: &str,
    v: &semver::Version,
    m: &crate::manifest::workspace::PackageMetadata,
    manifest: &Path,
) -> BTreeMap<String, String> {
    let opt = |o: &Option<String>| o.clone().unwrap_or_default();
    let mut env = BTreeMap::new();
    let mut set = |k: &str, val: String| {
        env.insert(k.to_string(), val);
    };
    set("CARGO_PKG_NAME", name.into());
    set("CARGO_PKG_VERSION", v.to_string());
    set("CARGO_PKG_VERSION_MAJOR", v.major.to_string());
    set("CARGO_PKG_VERSION_MINOR", v.minor.to_string());
    set("CARGO_PKG_VERSION_PATCH", v.patch.to_string());
    set("CARGO_PKG_VERSION_PRE", v.pre.to_string());
    set("CARGO_PKG_AUTHORS", m.authors.join(":"));
    set("CARGO_PKG_DESCRIPTION", opt(&m.description));
    set("CARGO_PKG_HOMEPAGE", opt(&m.homepage));
    set("CARGO_PKG_REPOSITORY", opt(&m.repository));
    set("CARGO_PKG_LICENSE", opt(&m.license));
    set("CARGO_PKG_LICENSE_FILE", opt(&m.license_file));
    set("CARGO_PKG_README", opt(&m.readme));
    set("CARGO_PKG_RUST_VERSION", opt(&m.rust_version));
    set(
        "CARGO_MANIFEST_DIR",
        manifest
            .parent()
            .expect("manifest parent")
            .display()
            .to_string(),
    );
    set("CARGO_MANIFEST_PATH", manifest.display().to_string());
    env
}

#[cfg(test)]
pub(crate) mod testing {
    use serde_json::{Value, json};

    // Old fixtures omit fields unrelated to the selection policy. Supply
    // those fields here so production parsing uses Cargo's full schema.
    fn target(target: &mut Value, edition: &str) {
        target
            .as_object_mut()
            .unwrap()
            .entry("src_path")
            .or_insert(json!("/fixture/src/lib.rs"));
        target
            .as_object_mut()
            .unwrap()
            .entry("edition")
            .or_insert(json!(edition));
    }

    pub(crate) fn messages(input: &str) -> String {
        input.lines().map(|line| {
            let Ok(mut value) = serde_json::from_str::<Value>(line) else { return line.to_owned() };
            if value["reason"] == "compiler-artifact" && value["target"].is_object() {
                target(&mut value["target"], "2021");
                let object = value.as_object_mut().unwrap();
                object.entry("package_id").or_insert(json!("path+file:///fixture#fixture@1.0.0"));
                object.entry("profile").or_insert(json!({"opt_level":"0","debug_assertions":true,"overflow_checks":true,"test":false}));
                object.entry("features").or_insert(json!([]));
                object.entry("fresh").or_insert(json!(false));
            }
            value.to_string()
        }).collect::<Vec<_>>().join("\n")
    }

    pub(crate) fn metadata(input: &[u8]) -> Vec<u8> {
        let mut value: Value = serde_json::from_slice(input).unwrap();
        let object = value.as_object_mut().unwrap();
        object.entry("workspace_root").or_insert(json!("/fixture"));
        object
            .entry("target_directory")
            .or_insert(json!("/fixture/target"));
        object.entry("version").or_insert(json!(1));
        object.entry("workspace_members").or_insert(json!([]));
        for package in value["packages"].as_array_mut().unwrap() {
            let object = package.as_object_mut().unwrap();
            object
                .entry("id")
                .or_insert(json!("path+file:///fixture#fixture@1.0.0"));
            object.entry("dependencies").or_insert(json!([]));
            object.entry("features").or_insert(json!({}));
            object.entry("targets").or_insert(json!([]));
            let edition = object
                .get("edition")
                .and_then(Value::as_str)
                .unwrap_or("2015")
                .to_owned();
            for t in package["targets"].as_array_mut().unwrap() {
                target(t, &edition);
            }
        }
        if let Some(nodes) = value
            .get_mut("resolve")
            .and_then(|r| r.get_mut("nodes"))
            .and_then(Value::as_array_mut)
        {
            for node in nodes {
                node.as_object_mut()
                    .unwrap()
                    .entry("dependencies")
                    .or_insert(json!([]));
            }
        }
        serde_json::to_vec(&value).unwrap()
    }
}
