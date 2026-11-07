//! Cargo supplies the baseline; only fields set in quon.rs override it.

use crate::error::{Error, Result};
use quon_model::{BuildModel, OptLevel, ProfileDef};
use std::collections::BTreeSet;
use std::path::Path;

pub(crate) fn explicit(model: &BuildModel, name: &str) -> Result<ProfileDef> {
    let handle = model
        .profiles
        .lookup(name)
        .ok_or_else(|| Error::Config(format!("unknown profile {name:?}")))?;
    super::resolve::flatten_profile(model, handle).map_err(|d| Error::Diagnostics(vec![d]))
}

fn tables(workspace: Option<&Path>) -> Result<toml::Table> {
    let Some(workspace) = workspace else {
        return Ok(toml::Table::new());
    };
    let path = workspace.join("Cargo.toml");
    let contents = std::fs::read_to_string(&path).map_err(|source| Error::Io {
        path: path.clone(),
        source,
    })?;
    let manifest: toml::Value = toml::from_str(&contents)
        .map_err(|e| Error::Config(format!("profiles in {}: {e}", path.display())))?;
    Ok(manifest
        .get("profile")
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default())
}

fn selected(model: &BuildModel, profile: &ProfileDef, tables: &toml::Table) -> String {
    let mut current = model.profiles.lookup(&profile.name);
    while let Some(handle) = current {
        let p = model.profiles.get(handle).expect("profile handle");
        if tables.contains_key(&p.name) {
            return p.name.clone();
        }
        // A constructor names its baseline even if its run settings inherit.
        if let Some(base) = &p.cargo_profile {
            return base.clone();
        }
        current = p.inherits;
    }
    "dev".into()
}

/// Cargo itself applies all native profile settings, including package and
/// build overrides. Do not flatten those tables into global CLI overrides.
pub(crate) fn cargo_base(
    model: &BuildModel,
    profile: &ProfileDef,
    workspace: &Path,
) -> Result<(String, String)> {
    let tables = tables(Some(workspace))?;
    let base = selected(model, profile, &tables);
    let mut private = "quon".to_string();
    // Do not overwrite a workspace profile, including one named quon.
    while tables.contains_key(&private) {
        private.push_str("-build");
    }
    Ok((base, private))
}

pub(super) fn baseline(model: &BuildModel, profile: &ProfileDef) -> Result<ProfileDef> {
    let tables = tables(model.profile_workspace.as_deref())?;
    // A hand-written Profile::new retains rustc defaults without a workspace.
    if model.profile_workspace.is_none() && profile.cargo_profile.is_none() {
        return Ok(ProfileDef::default());
    }
    let name = selected(model, profile, &tables);
    let mut chain = Vec::new();
    let mut visited = BTreeSet::new();
    let mut current = name.clone();
    let release = loop {
        if !visited.insert(current.clone()) {
            return Err(Error::Config(format!(
                "Cargo profile inheritance cycle at {current:?}"
            )));
        }
        let table = tables.get(&current).and_then(toml::Value::as_table);
        if let Some(table) = table {
            chain.push(table);
        }
        if matches!(current.as_str(), "dev" | "release") {
            break current == "release";
        }
        current = match current.as_str() {
            "test" => "dev".into(),
            "bench" => "release".into(),
            _ => table
                .and_then(|t| t.get("inherits"))
                .and_then(toml::Value::as_str)
                .ok_or_else(|| Error::Config(format!("Cargo profile {current:?} has no inherits")))?
                .into(),
        };
    };
    let mut baseline = ProfileDef {
        opt_level: Some(if release {
            OptLevel::Three
        } else {
            OptLevel::Zero
        }),
        debug_info: Some(!release),
        debug_assertions: Some(!release),
        overflow_checks: Some(!release),
        ..ProfileDef::default()
    };
    for table in chain.into_iter().rev() {
        if let Some(value) = table.get("opt-level") {
            baseline.opt_level = Some(
                OptLevel::parse(
                    &value
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| value.to_string()),
                )
                .ok_or_else(|| {
                    Error::Config(format!("Cargo profile {name:?}: invalid opt-level {value}"))
                })?,
            );
        }
        if let Some(value) = table.get("debug") {
            baseline.debug_info = Some(match value {
                toml::Value::Boolean(b) => *b,
                toml::Value::Integer(0) => false,
                toml::Value::Integer(2) => true,
                toml::Value::String(s) if s == "none" => false,
                toml::Value::String(s) if s == "full" => true,
                _ if model.direct_builds.is_empty() || profile.debug_info.is_some() => true,
                _ => {
                    return Err(Error::Config(format!(
                        "Cargo profile {name:?}: direct compilation supports debug = false or true; set debug_info in quon.rs or use a Cargo-compatible target"
                    )));
                }
            });
        }
        for (key, field) in [
            ("debug-assertions", &mut baseline.debug_assertions),
            ("overflow-checks", &mut baseline.overflow_checks),
        ] {
            if let Some(value) = table.get(key) {
                *field = Some(value.as_bool().ok_or_else(|| {
                    Error::Config(format!("Cargo profile {name:?}: {key} must be a boolean"))
                })?);
            }
        }
        if let Some(value) = table.get("lto") {
            baseline.lto = match value {
                toml::Value::Boolean(false) => None,
                toml::Value::Boolean(true) => Some("fat".into()),
                toml::Value::String(s) => Some(s.clone()),
                _ => {
                    return Err(Error::Config(format!(
                        "Cargo profile {name:?}: invalid lto {value}"
                    )));
                }
            };
        }
    }
    Ok(baseline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use quon_model::TargetSpec;

    #[test]
    fn custom_profiles_inherit_cargo_settings_and_keep_explicit_quon_values() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[profile.shipping]\ninherits='release'\nopt-level='z'\ndebug=true\n[profile.quon]\ninherits='dev'\n").unwrap();
        let mut model = BuildModel {
            project: Some(quon_model::ProjectDef {
                name: "profiles".into(),
                version: "0.1.0".into(),
                ..quon_model::ProjectDef::default()
            }),
            profile_workspace: Some(dir.path().into()),
            ..BuildModel::default()
        };
        let (release, _) = model.profiles.insert(
            "release".into(),
            ProfileDef {
                name: "release".into(),
                cargo_profile: Some("release".into()),
                target: Some(TargetSpec::Host),
                ..ProfileDef::default()
            },
        );
        let (shipping, _) = model.profiles.insert(
            "shipping".into(),
            ProfileDef {
                name: "shipping".into(),
                inherits: Some(release),
                opt_level: Some(OptLevel::Two),
                ..ProfileDef::default()
            },
        );
        model.profiles.insert(
            "child".into(),
            ProfileDef {
                name: "child".into(),
                inherits: Some(shipping),
                ..ProfileDef::default()
            },
        );
        let config = super::super::resolve(&model, "child", None, dir.path(), None).unwrap();
        assert_eq!(config.profile.opt_level, OptLevel::Two);
        assert!(config.profile.debug_info);
        assert!(!config.profile.debug_assertions);
        let p = explicit(&model, "child").unwrap();
        assert_eq!(
            cargo_base(&model, &p, dir.path()).unwrap(),
            ("shipping".into(), "quon-build".into())
        );
    }

    #[test]
    fn cargo_inheritance_cycles_return_a_contextual_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[profile.a]\ninherits='b'\n[profile.b]\ninherits='a'\n",
        )
        .unwrap();
        let mut model = BuildModel {
            profile_workspace: Some(dir.path().into()),
            ..BuildModel::default()
        };
        let profile = ProfileDef {
            name: "a".into(),
            ..ProfileDef::default()
        };
        model.profiles.insert("a".into(), profile.clone());
        assert!(
            baseline(&model, &profile)
                .unwrap_err()
                .to_string()
                .contains("cycle at \"a\"")
        );
    }
}
