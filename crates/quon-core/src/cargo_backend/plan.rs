use crate::error::{Error, Result};
use cargo_metadata::{Metadata, Package, Target};
use quon_model::{
    Arena, CargoBuild, CargoBuildOutput, CargoBuildRoot, CargoPackageDef, CargoTarget,
    CargoUnitDef, CrateType, RawBuildModel, RawCrateDef, RawGroupDef,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Select before manifest expansion, so Cargo-owned dependencies never enter
/// Quon's feature resolver, build-script runner, or compile cache.
pub(crate) fn plan(raw: &mut RawBuildModel, project: &Path) -> Result<()> {
    let Some(workspace) = raw.cargo_workspace.clone() else {
        return Ok(());
    };
    let roots: Vec<_> = raw
        .crates
        .iter()
        .filter(|(_, c)| c.manifest.is_some())
        .map(|(_, c)| c.clone())
        .collect();
    if roots.is_empty() && raw.host_tests.is_empty() {
        return Ok(());
    }
    let mut metadata = None;
    let ordinary_tests: Vec<_> = raw
        .host_tests
        .iter()
        .filter(|name| !raw.host_test_features.contains_key(*name))
        .cloned()
        .collect();
    let mixed_doctests = if ordinary_tests.len() > 1 {
        let metadata = metadata_for(&mut metadata, &project.join(&workspace.dir))?;
        let mut settings = BTreeSet::new();
        for name in &ordinary_tests {
            settings.extend(
                member(metadata, name)?
                    .targets
                    .iter()
                    .filter(|t| is_library(t))
                    .map(|t| t.doctest),
            );
        }
        settings.len() > 1
    } else {
        false
    };
    let mut domains: BTreeMap<String, Vec<RawCrateDef>> = BTreeMap::new();
    for root in roots {
        let group = raw
            .groups
            .lookup(&root.group)
            .and_then(|h| raw.groups.get(h))
            .ok_or_else(|| {
                Error::Config(format!(
                    "package {}: unknown group {}",
                    root.name, root.group
                ))
            })?;
        domains.entry(group.target.clone()).or_default().push(root);
    }
    let mut replaced = BTreeSet::new();
    let mut outputs = Vec::new();
    for (domain, roots) in domains {
        // Direct host tests may also need a root's ordinary library. Keep
        // those roots direct too, rather than publishing the same crate twice.
        if domain == "host" && mixed_doctests {
            raw.direct_builds.insert(
                domain,
                "host-test libraries mix enabled and disabled doctests".into(),
            );
            continue;
        }
        if let Some(reason) = direct_preflight(raw, &domain, &roots) {
            raw.direct_builds.insert(domain, reason);
            continue;
        }
        let metadata = metadata_for(&mut metadata, &project.join(&workspace.dir))?;
        if let Some(reason) = direct_reason(&domain, &roots, metadata)? {
            raw.direct_builds.insert(domain, reason);
            continue;
        }
        let mut build = CargoBuild {
            name: domain.clone(),
            workspace: workspace.dir.clone(),
            target: domain.clone(),
            roots: Vec::new(),
            outputs: Vec::new(),
            host_tests: false,
            external: false,
        };
        let index = raw.cargo_builds.len();
        for root in &roots {
            let manifest = root.manifest.as_ref().expect("selected manifest root");
            let pkg = member(metadata, &manifest.package)?;
            let features = features(pkg, &manifest.features, manifest.default_features);
            build.roots.push(CargoBuildRoot {
                package: pkg.name.to_string(),
                features: features.clone(),
            });
            let active = active_features(pkg, &features);
            let tests = if domain == "host" {
                BTreeSet::new()
            } else {
                runner_tests(pkg)?
            };
            let has_same_bin = pkg
                .targets
                .iter()
                .any(|t| t.is_bin() && t.name == pkg.name.as_str());
            for target in &pkg.targets {
                if !target.required_features.iter().all(|f| active.contains(f)) {
                    continue;
                }
                let (name, selector, kind) = if is_library(target) {
                    let name = if has_same_bin {
                        format!("{}@lib", pkg.name)
                    } else {
                        pkg.name.to_string()
                    };
                    let kind = if target.is_proc_macro() {
                        CrateType::ProcMacro
                    } else if target
                        .crate_types
                        .contains(&cargo_metadata::CrateType::StaticLib)
                    {
                        CrateType::StaticLib
                    } else {
                        CrateType::Lib
                    };
                    (name, CargoTarget::Lib, kind)
                } else if target.is_bin() {
                    (
                        target.name.clone(),
                        CargoTarget::Bin(target.name.clone()),
                        if root.crate_type == CrateType::RawBinary {
                            CrateType::RawBinary
                        } else {
                            CrateType::Bin
                        },
                    )
                } else if target.is_test() && target.test && tests.contains(&target.name) {
                    let name = if pkg
                        .targets
                        .iter()
                        .any(|t| !t.is_test() && t.name == target.name)
                    {
                        format!("{}@test", target.name)
                    } else {
                        target.name.clone()
                    };
                    (name, CargoTarget::Test(target.name.clone()), CrateType::Bin)
                } else {
                    continue;
                };
                let mut flags = root.rustc_flags.clone();
                for cfg in &root.cfg_flags {
                    flags.extend([
                        "--cfg".into(),
                        cfg.clone(),
                        "--check-cfg".into(),
                        check_cfg(cfg),
                    ]);
                }
                if kind.is_executable()
                    && let Some(script) = &root.linker_script
                {
                    let path = project.join(script);
                    let contents = std::fs::read(&path).map_err(|e| Error::Io {
                        path: path.clone(),
                        source: e,
                    })?;
                    flags.push(format!("-Clink-arg=-T{}", path.display()));
                    // Cargo cannot see a linker script passed as a compiler
                    // argument. Include its content in the final invocation's
                    // fingerprint, so editing it always relinks the binary.
                    flags.extend([
                        "--cfg".into(),
                        format!(
                            "quon_linker_script=\"{}\"",
                            blake3::hash(&contents).to_hex()
                        ),
                    ]);
                }
                build.outputs.push(CargoBuildOutput {
                    name: name.clone(),
                    package_id: pkg.id.to_string(),
                    source: target.src_path.to_string(),
                    selector,
                    rustc_flags: flags,
                });
                let mut output =
                    placeholder(pkg, target, name, &domain, &root.group, index, project);
                output.crate_type = kind;
                if target.is_test() {
                    let cargo = output.cargo.as_mut().expect("placeholder");
                    cargo.is_test = true;
                    cargo.test_only = true;
                }
                outputs.push(output);
            }
            replaced.insert(root.name.clone());
            let h = raw.groups.lookup(&root.group).expect("validated group");
            // This group contains only Cargo outputs. Sysroots and config
            // injection are managed only for direct groups.
            raw.groups.get_mut(h).expect("group handle").no_sysroot = true;
        }
        raw.cargo_builds.push(build);
    }
    // Ordinary host-test packages resolve together, as before. Packages with
    // explicit feature selections each get their own Cargo invocation.
    let tests = if workspace.vendored.is_some() {
        BTreeSet::new()
    } else {
        std::mem::take(&mut raw.host_tests)
    };
    let mut test_domains: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in tests {
        let key = if raw.host_test_features.contains_key(&name) {
            format!("host-tests:{name}")
        } else {
            "host-tests".into()
        };
        test_domains.entry(key).or_default().push(name);
    }
    for (name, packages) in test_domains {
        let metadata = metadata_for(&mut metadata, &project.join(&workspace.dir))?;
        let mut reason = None;
        for package in &packages {
            let pkg = member(metadata, package)?;
            if raw
                .host_test_features
                .get(package)
                .is_some_and(|features| features.iter().any(|f| f.contains('/')))
                || pkg.targets.iter().any(|t| {
                    t.is_proc_macro()
                        || (t.test && !t.required_features.is_empty())
                        || (is_library(t) && !t.test && t.doctest)
                })
            {
                reason = Some(format!(
                    "package {package} needs Quon's host-test target selection"
                ));
                break;
            }
        }
        // `cargo test --doc` forces disabled doctests. Selecting fewer roots
        // changes feature unification, so keep mixed groups on the direct path.
        if reason.is_none() && name == "host-tests" && mixed_doctests {
            reason = Some("host-test libraries mix enabled and disabled doctests".into());
        }
        if let Some(reason) = reason {
            raw.direct_builds.insert(name, reason);
            raw.host_tests.extend(packages);
            continue;
        }
        let index = raw.cargo_builds.len();
        let group = format!("cargo-build:{name}");
        raw.groups.insert(
            group.clone(),
            RawGroupDef {
                name: group.clone(),
                no_sysroot: true,
                ..Default::default()
            },
        );
        let mut build = CargoBuild {
            name,
            workspace: workspace.dir.clone(),
            target: "host".into(),
            roots: Vec::new(),
            outputs: Vec::new(),
            host_tests: true,
            external: false,
        };
        for name in packages {
            let pkg = member(metadata, &name)?;
            let selected: Vec<_> = raw
                .host_test_features
                .get(&name)
                .map(|f| f.iter().cloned().collect())
                .unwrap_or_default();
            let features = features(pkg, &selected, true);
            let active = active_features(pkg, &features);
            build.roots.push(CargoBuildRoot {
                package: name.clone(),
                features,
            });
            for target in &pkg.targets {
                if !target.test || !target.required_features.iter().all(|f| active.contains(f)) {
                    continue;
                }
                let (base, selector) = if is_library(target) {
                    (name.clone(), CargoTarget::LibTest)
                } else if target.is_bin() {
                    (
                        format!("{}@{}@bin-test", pkg.name, target.name),
                        CargoTarget::BinTest(target.name.clone()),
                    )
                } else if target.is_test() {
                    (
                        format!("{}@{}", pkg.name, target.name),
                        CargoTarget::Test(target.name.clone()),
                    )
                } else {
                    continue;
                };
                let output_name = format!("{base}@test@host-test");
                build.outputs.push(CargoBuildOutput {
                    name: output_name.clone(),
                    package_id: pkg.id.to_string(),
                    source: target.src_path.to_string(),
                    selector,
                    rustc_flags: Vec::new(),
                });
                let mut output =
                    placeholder(pkg, target, output_name, "host", &group, index, project);
                output.crate_type = CrateType::Test;
                let cargo = output.cargo.as_mut().expect("placeholder");
                cargo.test_only = true;
                cargo.host_test = true;
                if is_library(target) && target.doctest {
                    cargo.doctest_lib = Some(name.clone());
                }
                outputs.push(output);
            }
        }
        raw.cargo_builds.push(build);
    }
    let mut crates = Arena::new();
    for (_, c) in raw
        .crates
        .iter()
        .filter(|(_, c)| !replaced.contains(&c.name))
    {
        crates.insert(c.name.clone(), c.clone());
    }
    let handles: Vec<_> = raw.groups.iter().map(|(h, _)| h).collect();
    for h in handles {
        raw.groups
            .get_mut(h)
            .expect("group handle")
            .crates
            .retain(|c| !replaced.contains(c));
    }
    let output_names: BTreeSet<_> = outputs.iter().map(|o| o.name.as_str()).collect();
    for (_, declared) in crates
        .iter()
        .filter(|(_, c)| c.manifest.is_none() && c.cargo.is_none())
    {
        for dep in declared.deps.values() {
            if output_names.contains(dep.crate_name.as_str()) {
                return Err(Error::Config(format!(
                    "crate '{}' declared with Crate depends on Cargo package output '{}'; declare it with Package instead",
                    declared.name, dep.crate_name
                )));
            }
        }
    }
    for output in outputs {
        let group = raw.groups.lookup(&output.group).expect("output group");
        raw.groups
            .get_mut(group)
            .expect("group handle")
            .crates
            .push(output.name.clone());
        let name = output.name.clone();
        if !crates.insert(name.clone(), output).1 {
            return Err(Error::Config(format!(
                "Cargo output name '{name}' collides with another crate"
            )));
        }
    }
    raw.crates = crates;
    Ok(())
}

fn member<'a>(metadata: &'a Metadata, name: &str) -> Result<&'a Package> {
    metadata
        .packages
        .iter()
        .find(|p| p.name == name && metadata.workspace_members.contains(&p.id))
        .ok_or_else(|| {
            Error::Config(format!(
                "package '{name}' is not a member of the Cargo workspace at {}",
                metadata.workspace_root
            ))
        })
}

fn metadata_for<'a>(cache: &'a mut Option<Metadata>, root: &Path) -> Result<&'a Metadata> {
    if cache.is_none() {
        *cache = Some(crate::cargo::workspace_metadata(root)?);
    }
    Ok(cache.as_ref().expect("loaded metadata"))
}

fn direct_preflight(raw: &RawBuildModel, domain: &str, roots: &[RawCrateDef]) -> Option<String> {
    // Quon's directory-source contract permits editing vendored sources.
    // Cargo validates their archive checksums, so keep this mode direct.
    if raw
        .cargo_workspace
        .as_ref()
        .is_some_and(|w| w.vendored.is_some())
    {
        return Some("editable vendored sources".into());
    }
    if domain != "host"
        && let Some(t) = raw.targets.lookup(domain).and_then(|h| raw.targets.get(h))
        && t.builds_sysroot()
    {
        return Some("target requires a Quon-built sysroot".into());
    }
    for root in roots {
        let group = raw.groups.get(raw.groups.lookup(&root.group)?)?;
        let why = if group.config {
            Some("generated configuration dependency")
        } else if group.no_sysroot {
            Some("disabled sysroot")
        } else if !group.shared_flags.is_empty() {
            Some("per-group compiler flags")
        } else if !root.artifact_env.is_empty() || !root.artifact_deps.is_empty() {
            Some("compiler artifact inputs")
        } else if !root.requires_config.is_empty() {
            Some("configuration-gated package")
        } else {
            None
        };
        if let Some(why) = why {
            return Some(format!("package {} requires {why}", root.name));
        }
    }
    None
}

fn direct_reason(
    domain: &str,
    roots: &[RawCrateDef],
    metadata: &Metadata,
) -> Result<Option<String>> {
    if roots.len() > 1
        && roots.iter().any(|r| {
            !r.rustc_flags.is_empty() || !r.cfg_flags.is_empty() || r.linker_script.is_some()
        })
    {
        return Ok(Some("several package roots with per-output flags".into()));
    }
    for root in roots {
        let pkg = member(
            metadata,
            &root.manifest.as_ref().expect("manifest root").package,
        )?;
        let tests = runner_tests(pkg)?;
        let why = if pkg.targets.iter().any(|t| t.is_proc_macro()) {
            Some("a host proc-macro root")
        } else if domain == "host" && !tests.is_empty() {
            Some("Quon integration tests")
        } else if domain != "host"
            && pkg.targets.iter().any(|t| t.is_test())
            && (!root.rustc_flags.is_empty()
                || !root.cfg_flags.is_empty()
                || root.linker_script.is_some())
        {
            // Cargo builds implicit package binaries for integration tests.
            // Final rustc arguments cannot reach those binaries. Use target
            // flags and Cargo build-script link arguments, or stay direct.
            Some("integration tests whose implicit binaries need per-package flags")
        } else if domain != "host"
            && pkg
                .targets
                .iter()
                .any(|t| t.is_test() && t.test && !tests.contains(&t.name))
        {
            Some("libtest integration tests on a cross target")
        } else if pkg.targets.iter().any(|t| t.is_dylib() || t.is_cdylib()) {
            Some("a library crate type outside Quon's artifact model")
        } else if roots.len() > 1 && pkg.targets.iter().any(|t| !t.required_features.is_empty()) {
            Some("target selection using features from other package roots")
        } else if root.crate_type == CrateType::RawBinary && !pkg.targets.iter().any(|t| t.is_bin())
        {
            Some("a raw binary without a bin target")
        } else if pkg.targets.iter().any(is_library)
            && (!root.rustc_flags.is_empty() || !root.cfg_flags.is_empty())
        {
            Some("per-package flags must also apply when the library is a dependency")
        } else if root
            .manifest
            .as_ref()
            .expect("manifest root")
            .features
            .iter()
            .any(|f| f.contains('/'))
        {
            Some("dependency feature overrides")
        } else {
            None
        };
        if let Some(why) = why {
            return Ok(Some(format!("package {} requires {why}", pkg.name)));
        }
    }
    Ok(None)
}

pub(crate) fn runner_tests(pkg: &Package) -> Result<BTreeSet<String>> {
    if !pkg.targets.iter().any(|t| t.is_test()) {
        return Ok(BTreeSet::new());
    }
    // Metadata identifies targets but omits their harness setting. Host
    // harness=false tests use Quon's runner path; ordinary host integration
    // tests belong to the separately selected Cargo host-test build.
    let path = pkg.manifest_path.as_std_path();
    let text = std::fs::read_to_string(path).map_err(|e| Error::Io {
        path: path.into(),
        source: e,
    })?;
    let manifest: toml::Value =
        toml::from_str(&text).map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
    Ok(manifest
        .get("test")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|t| t.get("harness").and_then(toml::Value::as_bool) == Some(false))
        .filter_map(|t| {
            t.get("name")
                .and_then(toml::Value::as_str)
                .map(str::to_owned)
        })
        .collect())
}

fn features(pkg: &Package, selected: &[String], default: bool) -> Vec<String> {
    let mut features: BTreeSet<_> = selected.iter().cloned().collect();
    if default && pkg.features.contains_key("default") {
        features.insert("default".into());
    }
    features.into_iter().collect()
}

fn active_features(pkg: &Package, selected: &[String]) -> BTreeSet<String> {
    let mut active: BTreeSet<_> = selected.iter().cloned().collect();
    loop {
        let mut next = active.clone();
        for feature in &active {
            if let Some(values) = pkg.features.get(feature) {
                next.extend(
                    values
                        .iter()
                        .filter(|s| pkg.features.contains_key(*s))
                        .cloned(),
                );
            }
        }
        if next == active {
            return active;
        }
        active = next;
    }
}

fn is_library(target: &Target) -> bool {
    target.is_lib() || target.is_rlib() || target.is_staticlib() || target.is_proc_macro()
}

fn check_cfg(cfg: &str) -> String {
    match cfg.split_once('=') {
        Some((name, value)) => format!("cfg({}, values({}))", name.trim(), value.trim()),
        None => format!("cfg({})", cfg.trim()),
    }
}

fn placeholder(
    pkg: &Package,
    target: &Target,
    name: String,
    domain: &str,
    group: &str,
    build: usize,
    project: &Path,
) -> RawCrateDef {
    let dir = pkg.manifest_path.parent().expect("Cargo manifest parent");
    let path = dir
        .as_std_path()
        .strip_prefix(project)
        .unwrap_or(dir.as_std_path())
        .display()
        .to_string();
    let root = target
        .src_path
        .strip_prefix(dir)
        .unwrap_or(&target.src_path)
        .to_string();
    let mut env = package_env(pkg);
    env.insert("CARGO_CRATE_NAME".into(), target.name.replace('-', "_"));
    env.insert("CARGO_PRIMARY_PACKAGE".into(), "1".into());
    if target.is_bin() {
        env.insert("CARGO_BIN_NAME".into(), target.name.clone());
    }
    RawCrateDef {
        name,
        path: path.clone(),
        root: Some(root),
        edition: target.edition.to_string(),
        target: domain.into(),
        group: group.into(),
        is_project_crate: true,
        cargo: Some(CargoUnitDef {
            build: Some(build),
            rustc_name: target.name.replace('-', "_"),
            package: CargoPackageDef {
                name: pkg.name.to_string(),
                version: pkg.version.to_string(),
                manifest_dir: path,
                ..Default::default()
            },
            declared_features: pkg.features.keys().cloned().collect(),
            env,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn package_env(pkg: &Package) -> BTreeMap<String, String> {
    let metadata = crate::manifest::workspace::PackageMetadata {
        authors: pkg.authors.clone(),
        description: pkg.description.clone(),
        homepage: pkg.homepage.clone(),
        repository: pkg.repository.clone(),
        license: pkg.license.clone(),
        license_file: pkg.license_file.as_ref().map(ToString::to_string),
        readme: pkg.readme.as_ref().map(ToString::to_string),
        rust_version: pkg.rust_version.as_ref().map(ToString::to_string),
    };
    crate::cargo::package_env(
        pkg.name.as_str(),
        &pkg.version,
        &metadata,
        pkg.manifest_path.as_std_path(),
    )
}
