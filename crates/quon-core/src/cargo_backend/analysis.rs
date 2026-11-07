//! Editor expansion is separate from compilation. Cargo still owns the build.

use super::execute::target_dir;
use crate::compile::CompileCtx;
use crate::error::{Error, Result};
use cargo_metadata::Message;
use quon_model::{BuildModel, ConfigValue, ResolvedConfig, ResolvedValue};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) fn analysis_model(
    ctx: &CompileCtx,
    model: &BuildModel,
    resolved: &ResolvedConfig,
) -> Result<Option<(BuildModel, ResolvedConfig)>> {
    let Some(inputs) = &model.manifest_inputs else {
        return Ok(None);
    };
    let mut raw = (**inputs).clone();
    crate::manifest::lower::expand(
        &mut raw,
        &resolved.project_root,
        &ctx.rustc_info,
        Some(ctx.layout.root()),
    )?;
    let (mut expanded, diagnostics) = quon_model::intern(raw);
    expanded.profile_workspace = model.profile_workspace.clone();
    expanded.config_source = model.config_source;
    if !diagnostics.is_empty() {
        return Err(Error::Config(format!(
            "editor package expansion: {diagnostics:?}"
        )));
    }
    crate::vendor::auto_register_vendored_deps(&mut expanded, &ctx.layout, &resolved.project_root)?;
    let overrides: BTreeMap<_, _> = resolved
        .options
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                match v {
                    ResolvedValue::Bool(v) => ConfigValue::Bool(*v),
                    ResolvedValue::Tristate(v) => ConfigValue::Tristate(*v),
                    ResolvedValue::U32(v) => ConfigValue::U32(*v),
                    ResolvedValue::U64(v) => ConfigValue::U64(*v),
                    ResolvedValue::String(v) => ConfigValue::Str(v.clone()),
                    ResolvedValue::Choice(v) => ConfigValue::Choice(v.clone()),
                    ResolvedValue::List(v) => ConfigValue::List(v.clone()),
                },
            )
        })
        .collect();
    let target = resolved
        .profile
        .cross_target()
        .and_then(|h| model.targets.get(h))
        .map(|t| t.name.as_str());
    let config = crate::resolve_config(
        &expanded,
        &resolved.profile.name,
        target,
        &resolved.project_root,
        Some(&overrides),
    )?;
    Ok(Some((expanded, config)))
}

/// Use the last successful Cargo build's cfgs, OUT_DIR and proc-macro paths,
/// just as direct builds use their last successful build-script records.
pub(crate) fn annotate_analysis(
    ctx: &CompileCtx,
    model: &BuildModel,
    json: &mut Value,
) -> Result<()> {
    for build in &model.cargo_builds {
        let dir = target_dir(ctx, build);
        let bytes = match std::fs::read(dir.join("last-build.json")) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(Error::Io {
                    path: dir,
                    source: e,
                });
            }
        };
        let messages: Vec<Message> = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Config(format!("Cargo editor outputs {}: {e}", dir.display())))?;
        let triple = if build.target == "host" {
            ctx.rustc_info.host_triple.as_str()
        } else {
            &model
                .targets
                .get(model.targets.lookup(&build.target).expect("planned target"))
                .expect("target handle")
                .spec
        };
        let target_dir = dir.join(triple);
        for message in &messages {
            let Message::CompilerArtifact(artifact) = message else {
                continue;
            };
            if artifact.target.is_custom_build() {
                continue;
            }
            let cross = build.target != "host"
                && artifact
                    .filenames
                    .iter()
                    .any(|p| p.as_std_path().starts_with(&target_dir));
            let script = messages.iter().find_map(|m| match m {
                Message::BuildScriptExecuted(b)
                    if b.package_id == artifact.package_id
                        && (b.out_dir.as_std_path().starts_with(&target_dir)
                            == artifact
                                .filenames
                                .iter()
                                .any(|p| p.as_std_path().starts_with(&target_dir))) =>
                {
                    Some(b)
                }
                _ => None,
            });
            for entry in json["crates"].as_array_mut().into_iter().flatten() {
                if entry["root_module"]
                    .as_str()
                    .is_none_or(|s| Path::new(s) != artifact.target.src_path.as_std_path())
                    || entry["target"].as_str() != cross.then_some(triple)
                {
                    continue;
                }
                if artifact.target.is_proc_macro()
                    && let Some(path) = artifact
                        .filenames
                        .iter()
                        .find(|p| matches!(p.extension(), Some("dylib" | "so" | "dll")))
                {
                    entry["proc_macro_dylib_path"] = Value::String(path.to_string());
                }
                if let Some(script) = script {
                    let env = entry["env"]
                        .as_object_mut()
                        .expect("analyzer environment object");
                    env.insert("OUT_DIR".into(), Value::String(script.out_dir.to_string()));
                    for (k, v) in &script.env {
                        env.insert(k.clone(), Value::String(v.clone()));
                    }
                    if let Some(cfgs) = entry["cfg"].as_array_mut() {
                        for cfg in &script.cfgs {
                            let v = Value::String(cfg.clone());
                            if !cfgs.contains(&v) {
                                cfgs.push(v);
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
